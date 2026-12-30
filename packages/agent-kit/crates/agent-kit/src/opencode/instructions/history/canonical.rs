//! Match the core's canonical JSON byte representation for instruction values.
use super::Invalid;
use crate::{
    opencode::encoding::{self, Order},
    storage,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(super) fn digest(value: &Value, bytes: usize) -> Result<String, Invalid> {
    let out = encoding::stringify(value, bytes, Order::Canonical)?;
    Ok(storage::hex(&Sha256::digest(out.as_bytes())))
}
