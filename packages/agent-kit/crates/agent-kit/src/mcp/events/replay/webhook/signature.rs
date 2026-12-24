//! Standard Webhooks signatures on exact request bytes.
use super::{Result, Value, invalid};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use ring::hmac;

/// A different key is required for every subscription. Never log this
/// value, the subscribe frame, the callback URL or the signed body.
pub struct Secret {
    encoded: String,
    key: hmac::Key,
}

/// Required request headers, after rejecting duplicate fields.
#[derive(Clone, Copy)]
pub struct Headers<'a> {
    pub subscription: &'a str,
    pub message: &'a str,
    pub timestamp: &'a str,
    pub signature: &'a str,
}

/// Send exactly these bytes in a single HTTPS POST with JSON content type.
/// Recheck the resolved destination and connect to that address directly.
/// Keep the approved TLS server name. Never follow redirects.
pub struct Post<'a> {
    pub url: &'a str,
    pub headers: Headers<'a>,
    pub body: &'a [u8],
}

fn signed_bytes(message: &str, timestamp: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!("{message}.{timestamp}.").into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

impl Secret {
    /// Create a fresh secret on the receiver side.
    ///
    /// # Errors
    /// Fails when the operating system random source is unavailable.
    pub fn generate() -> Result<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).map_err(|_| invalid())?;
        Self::read(&format!("whsec_{}", STANDARD.encode(bytes)))
    }

    /// Restore one reviewed secret from private storage.
    ///
    /// # Errors
    /// Rejects a malformed prefix, encoding or key length.
    pub fn read(encoded: &str) -> Result<Self> {
        let value = encoded
            .strip_prefix("whsec_")
            .filter(|s| (32..=88).contains(&s.len()))
            .ok_or_else(invalid)?;
        let bytes = STANDARD
            .decode(value)
            .or_else(|_| STANDARD_NO_PAD.decode(value))
            .map_err(|_| invalid())?;
        if !(24..=64).contains(&bytes.len()) {
            return Err(invalid());
        }
        Ok(Self {
            encoded: encoded.into(),
            key: hmac::Key::new(hmac::HMAC_SHA256, &bytes),
        })
    }

    /// Export only to a private secret store or an approved receiver.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.encoded
    }

    fn signature(&self, bytes: &[u8]) -> String {
        format!(
            "v1,{}",
            STANDARD.encode(hmac::sign(&self.key, bytes).as_ref())
        )
    }

    pub(super) fn signatures(
        &self,
        previous: Option<&Self>,
        message: &str,
        timestamp: &str,
        body: &[u8],
    ) -> String {
        let bytes = signed_bytes(message, timestamp, body);
        let mut signature = self.signature(&bytes);
        if let Some(previous) = previous {
            signature.push(' ');
            signature.push_str(&previous.signature(&bytes));
        }
        signature
    }

    /// Verify the raw POST before decoding it. Bind the expected ID to
    /// the approved endpoint and key, never solely to an incoming header.
    /// Deduplicate message IDs in your durable inbox before acknowledging.
    ///
    /// # Errors
    /// Refuses wrong routing, an excessive body, stale or future timestamps
    /// outside the tolerance, invalid signatures and malformed JSON.
    pub fn verify(
        &self,
        expected: &str,
        headers: Headers<'_>,
        body: &[u8],
        unix_seconds: u64,
        tolerance: u64,
    ) -> Result<Value> {
        if expected.is_empty()
            || expected != headers.subscription
            || !(1..=256).contains(&headers.message.len())
            || !headers
                .message
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'_' | b'-'))
            || headers.signature.len() > 4096
            || body.len() >= crate::relay::FRAME_BYTES
            || headers.timestamp.len() > 20
            || !headers.timestamp.bytes().all(|v| v.is_ascii_digit())
        {
            return Err(invalid());
        }
        let at = headers.timestamp.parse::<u64>().map_err(|_| invalid())?;
        if at.abs_diff(unix_seconds) > tolerance {
            return Err(invalid());
        }
        let bytes = signed_bytes(headers.message, headers.timestamp, body);
        let verified = headers
            .signature
            .split_ascii_whitespace()
            .filter_map(|field| field.strip_prefix("v1,"))
            .filter(|raw| raw.len() == 44)
            .filter_map(|raw| STANDARD.decode(raw).ok())
            .any(|tag| hmac::verify(&self.key, &bytes, &tag).is_ok());
        if !verified {
            return Err(invalid());
        }
        let value: Value = serde_json::from_slice(body).map_err(|_| invalid())?;
        if !value.is_object() {
            return Err(invalid());
        }
        Ok(value)
    }
}
