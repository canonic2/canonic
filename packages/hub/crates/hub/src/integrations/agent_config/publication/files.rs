//! Whole-file skill effects encoded in the existing private publication journal.
//! Empty entry keys identify files, keeping the same ownership/recovery engine.

use crate::integrations::agent_config::{Error, Result};
use crate::integrations::agent_setup::storage;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Desired files cannot alias a differently spelled retained receipt. Check
/// every receipt, including unselected owners and planned withdrawals, before
/// the entry ownership table can mistake an alias for an unowned exact match.
pub(super) fn admit_paths(
    root: &super::Root,
    desired: &BTreeMap<super::EntryKey, super::Desired>,
    receipts: &super::Receipts,
) -> Result<()> {
    if !desired.keys().any(|entry| entry.key.is_empty()) {
        return Ok(());
    }
    let mut owned: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for receipt in receipts.entries.values() {
        let path = root.path.join(&receipt.destination);
        owned
            .entry(super::super::skills::path_key(&path.to_string_lossy()))
            .or_default()
            .insert(&receipt.destination);
    }
    for entry in desired.keys().filter(|entry| entry.key.is_empty()) {
        let path = root.path.join(&entry.destination);
        let identity = super::super::skills::path_key(&path.to_string_lossy());
        if let Some(paths) = owned.get(&identity) {
            for previous in paths {
                if root.path.join(previous) != path {
                    return Err(Error::OwnershipConflict(format!(
                        "{} collides by case or Unicode normalization with retained Hub output {previous}; withdraw the old spelling in a separate reviewed sync before publishing the new spelling",
                        entry.destination
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn value(bytes: &[u8], execute_bits: u32) -> Value {
    let mut value = identity(bytes, execute_bits);
    value["bytes"] = json!(STANDARD.encode(bytes));
    value["executable"] = json!(execute_bits != 0);
    value
}

fn identity(bytes: &[u8], execute_bits: u32) -> Value {
    json!({"sha256":crate::interface::hash::digest(bytes), "execute_bits":execute_bits})
}

pub(super) fn retained(whole: bool, value: &Value) -> Value {
    if whole {
        json!({"sha256":value["sha256"], "execute_bits":value["execute_bits"]})
    } else {
        value.clone()
    }
}

pub(super) fn same(whole: bool, left: Option<&Value>, right: Option<&Value>) -> bool {
    left.map(|value| retained(whole, value)) == right.map(|value| retained(whole, value))
}

pub(super) fn validate_identity(value: &Value) -> Result<()> {
    let valid = value
        .get("sha256")
        .and_then(Value::as_str)
        .is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        && value
            .get("execute_bits")
            .and_then(Value::as_u64)
            .is_some_and(|bits| bits & !0o111 == 0);
    if !valid {
        return Err(Error::RecoveryRequired(
            "Invalid retained native skill identity".into(),
        ));
    }
    Ok(())
}

struct Content {
    bytes: Vec<u8>,
    execute_bits: u32,
    executable: bool,
}

fn decode(value: &Value) -> Result<Content> {
    validate_identity(value)?;
    let failure = || Error::RecoveryRequired("Invalid retained native skill file".into());
    let encoded = value
        .get("bytes")
        .and_then(Value::as_str)
        .ok_or_else(failure)?;
    if encoded.len() as u64 > storage::LIMIT.div_ceil(3) * 4 {
        return Err(failure());
    }
    let bytes = STANDARD.decode(encoded).map_err(|_| failure())?;
    if bytes.len() as u64 > storage::LIMIT {
        return Err(failure());
    }
    if value["sha256"].as_str() != Some(crate::interface::hash::digest(&bytes).as_str()) {
        return Err(failure());
    }
    let executable = value
        .get("executable")
        .and_then(Value::as_bool)
        .ok_or_else(failure)?;
    let execute_bits = value
        .get("execute_bits")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| n & !0o111 == 0 && (*n != 0) == executable)
        .ok_or_else(failure)?;
    Ok(Content {
        bytes,
        execute_bits,
        executable,
    })
}

pub(super) fn validate(value: &Value) -> Result<()> {
    decode(value).map(|_| ())
}

pub(crate) fn read(path: &Path, whole: bool) -> Result<Option<String>> {
    if !whole {
        return storage::read(path).map_err(|e| super::codec(&e, &path.to_string_lossy()));
    }
    storage::read_file(path)
        .map_err(|e| Error::Other(e.into()))?
        .map(|(bytes, mode)| {
            serde_json::to_string(&identity(&bytes, mode)).map_err(|e| Error::Other(e.into()))
        })
        .transpose()
}

#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "only Unix reads permission bits")
)]
pub(super) fn needs_owner_only(path: &Path) -> Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(metadata) => Ok(metadata.permissions().mode() & 0o077 != 0),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(false)
    }
}

pub(crate) fn write(
    path: &Path,
    whole: bool,
    after: Option<&str>,
    before: Option<&str>,
    owner_only: bool,
) -> Result<()> {
    if !whole {
        return storage::write(path, after.unwrap_or_default(), false, before)
            .map_err(|e| Error::Stale(format!("{}: {e}", path.display())));
    }
    let parse = |v: &str| {
        serde_json::from_str::<Value>(v)
            .map_err(|_| Error::RecoveryRequired("Invalid retained file effect".into()))
            .and_then(|v| decode(&v))
    };
    let before = before
        .map(|text| {
            serde_json::from_str::<Value>(text)
                .map_err(|_| Error::RecoveryRequired("Invalid retained file identity".into()))
        })
        .transpose()?;
    if let Some(before) = &before {
        validate_identity(before)?;
    }
    let observed = storage::read_file(path).map_err(|e| Error::Other(e.into()))?;
    let unchanged = match (before.as_ref(), observed.as_ref()) {
        (None, None) => true,
        (Some(before), Some((bytes, mask))) => before == &identity(bytes, *mask),
        _ => false,
    };
    if !unchanged {
        return Err(Error::Stale(
            "Native skill file changed before publication".into(),
        ));
    }
    if let Some(after) = after {
        let content = parse(after)?;
        let execute_bits = content.execute_bits;
        let staged = storage::stage_bytes(path, &content.bytes, owner_only)
            .map_err(|e| Error::Other(e.into()))?;
        staged
            .execute_bits(if owner_only {
                execute_bits & 0o100
            } else {
                execute_bits
            })
            .map_err(|e| Error::Other(e.into()))?;
        staged
            .replace_file(observed.as_ref())
            .map_err(|e| Error::Stale(e.to_string()))
    } else {
        storage::safe(path).map_err(|e| Error::Other(e.into()))?;
        if storage::read_file(path).map_err(|e| Error::Other(e.into()))? != observed {
            return Err(Error::Stale(
                "Native skill file changed before withdrawal".into(),
            ));
        }
        if observed.is_some() {
            std::fs::remove_file(path)?;
            if let Some(parent) = path.parent() {
                crate::workspaces::storage::sync(&std::fs::File::open(parent)?)?;
            }
        }
        Ok(())
    }
}

pub(crate) fn review(value: &Value) -> Value {
    let Ok(content) = decode(value) else {
        return json!("<unreadable>");
    };
    match String::from_utf8(content.bytes) {
        Ok(text) => {
            json!({"content":text,"executable":content.executable,"execute_bits":content.execute_bits})
        }
        Err(error) => {
            let bytes = error.into_bytes();
            json!({"binary_bytes":bytes.len(),"sha256":crate::interface::hash::digest(&bytes),"executable":content.executable,"execute_bits":content.execute_bits})
        }
    }
}

/// Reclaim empty directories only inside a withdrawn skill's recorded bundle.
/// This runs on repair too, even when the file deletion was already completed.
pub(super) fn prune(root: &super::Root, effects: &[super::Effect]) -> Result<()> {
    for effect in effects
        .iter()
        .filter(|e| e.key.is_empty() && e.desired.is_none())
    {
        let file = root.path.join(&effect.destination);
        let bundle = effect
            .bundle_root
            .as_ref()
            .map(|p| root.path.join(p))
            .ok_or_else(|| {
                Error::RecoveryRequired("Missing native skill cleanup boundary".into())
            })?;
        if bundle
            .file_name()
            .is_none_or(|n| n != effect.alias.as_str())
            || bundle
                .parent()
                .is_none_or(|p| p.file_name().is_none_or(|n| n != "skills"))
            || file == bundle
            || !file.starts_with(&bundle)
        {
            return Err(Error::RecoveryRequired(
                "Invalid retained skill cleanup boundary".into(),
            ));
        }
        let mut directory = file.parent();
        while let Some(path) = directory.filter(|path| path.starts_with(&bundle)) {
            storage::safe(path).map_err(|e| Error::Other(e.into()))?;
            match std::fs::remove_dir(path) {
                Ok(()) => {
                    if let Some(parent) = path.parent() {
                        crate::workspaces::storage::sync(&std::fs::File::open(parent)?)?;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
                Err(e) => return Err(e.into()),
            }
            directory = path.parent();
        }
    }
    Ok(())
}
