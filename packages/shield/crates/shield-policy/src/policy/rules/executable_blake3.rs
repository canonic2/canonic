//! Requirements pinning a canonical project executable by BLAKE3 digest.
use super::Error;
use serde_json::Value;
use std::path::Path;

pub(crate) const KEY: &str = "executable_blake3";
pub(crate) const CAPABILITY: &str = "executable-blake3-v1";

pub(super) fn validate(value: &Value) -> Result<(), Error> {
    let hex = value.as_str().ok_or(Error::Syntax)?;
    if hex.len() != 64 || blake3::Hash::from_hex(hex).is_err() {
        return Err(Error::Contract(
            "executable_blake3 requires a 64-character hexadecimal BLAKE3 digest",
        ));
    }
    Ok(())
}

pub(super) fn validate_rule(conditions: &Value) -> Result<(), Error> {
    if conditions["domain"] != "argv"
        || !conditions["executable"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_absolute() && !path.contains('\0'))
        || conditions["arguments"]["kind"] != "exact"
        || conditions["cwd"]["exact"]["root"] != "project"
    {
        return Err(Error::Contract(
            "executable_blake3 needs an absolute executable, exact argv and exact project cwd",
        ));
    }
    Ok(())
}
