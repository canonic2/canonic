//! Diagnostic data and pure processing, below collection and application ownership.
use crate::error::{Error, Result};
use sha2::{Digest, Sha256};
pub mod analysis;
pub mod android;
pub mod apple;
pub mod model;
pub mod native_trace;
pub mod observability;
pub fn digest(value: &[u8]) -> String {
    crate::hex::encode(&Sha256::digest(value))
}
pub fn validate_id(value: &str, prefix: &str) -> Result<()> {
    if value.len() != prefix.len() + 32
        || !value.starts_with(prefix)
        || !value[prefix.len()..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::invalid(format!(
            "A diagnostic ID is {prefix} and 32 hexadecimal digits; use one a diagnostics tool returned"
        )));
    }
    Ok(())
}
