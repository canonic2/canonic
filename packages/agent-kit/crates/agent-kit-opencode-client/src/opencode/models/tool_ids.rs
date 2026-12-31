//! Adapt tool identifiers on a private replay copy. The host still selects
//! eligible messages, filters provider metadata and authorizes native replay.
use super::{Invalid, id};
use crate::storage::hex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

fn short(value: &str) -> bool {
    value.encode_utf16().nth(40).is_none()
}

fn candidate(original: &str) -> String {
    format!("call_{}", hex(&Sha256::digest(original.as_bytes())[..16]))
}

#[derive(Default)]
struct Names {
    used: HashSet<String>,
    replacements: HashMap<String, String>,
}

impl Names {
    fn reserve(&mut self, key: &Value) -> Result<(), Invalid> {
        let original = id(key)?;
        if short(original) {
            self.used.insert(original.to_owned());
        }
        Ok(())
    }

    fn replace(&mut self, key: &mut Value) -> Result<(), Invalid> {
        let original = id(key)?;
        if short(original) {
            return Ok(());
        }
        let name = self
            .replacements
            .entry(original.to_owned())
            .or_insert_with(|| {
                let mut alias = candidate(original);
                let mut attempt = 0_u64;
                while !self.used.insert(alias.clone()) {
                    attempt += 1;
                    alias = candidate(&format!("{original}:{attempt}"));
                }
                alias
            });
        *key = Value::String(name.clone());
        Ok(())
    }

    fn reserve_native(&mut self, row: &Value) -> Result<(), Invalid> {
        let entries = &row["native"]["messages"];
        if row["status"] != "completed" || entries.is_null() {
            return Ok(());
        }
        for entry in entries.as_array().ok_or(Invalid)? {
            for part in entry["content"].as_array().ok_or(Invalid)? {
                if part["type"] == "tool-call" || part["type"] == "tool-result" {
                    self.reserve(&part["id"])?;
                }
            }
        }
        Ok(())
    }
}

fn model(value: &Value) -> Result<(&str, &str), Invalid> {
    Ok((id(&value["providerID"])?, id(&value["id"])?))
}

/// Project the complete ordered set of selected `OpenCode` rows for a
/// target model reference. Include all pages in one call. Native windows
/// reserve identifiers but are never edited.
///
/// # Errors
/// Rejects missing model references, malformed content lists and empty IDs.
pub fn project(history: &[Value], target: &Value) -> Result<Vec<Value>, Invalid> {
    let target = model(target)?;
    let mut names = Names::default();
    let mut rows = history.to_vec();
    let mut pending = Vec::new();
    for row in &mut rows {
        if row["type"] == "compaction" {
            names.reserve_native(row)?;
        } else if row["type"] == "assistant" {
            let source = model(&row["model"])?;
            let same = source == target;
            let provider = source.0 == target.0;
            for part in row
                .get_mut("content")
                .and_then(Value::as_array_mut)
                .ok_or(Invalid)?
            {
                if part["type"] != "tool" {
                    continue;
                }
                names.reserve(&part["id"])?;
                let hosted = provider && part["executed"] == true;
                if !same && !hosted {
                    pending.push(&mut part["id"]);
                }
            }
        }
    }
    for key in pending {
        names.replace(key)?;
    }
    Ok(rows)
}

/// Adapt a Messages request whose client tools all came from one model.
/// Supply explicit source and target references with `providerID` and `id`.
/// Pass the result to the host's chosen proxy route. Server tools and
/// nested tool data are opaque.
///
/// # Errors
/// Rejects invalid model references, missing messages or invalid call IDs.
pub fn for_messages(request: &Value, source: &Value, target: &Value) -> Result<Value, Invalid> {
    let change = model(source)? != model(target)?;
    let mut body = request.clone();
    let rows = body
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .ok_or(Invalid)?;
    let mut names = Names::default();
    let mut pending = Vec::new();
    for row in rows {
        let assistant = row["role"] == "assistant";
        let user = row["role"] == "user";
        let Some(parts) = row.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for part in parts {
            let field = match part["type"].as_str() {
                Some("tool_use") if assistant => "id",
                Some("tool_result") if user => "tool_use_id",
                _ => continue,
            };
            names.reserve(&part[field])?;
            if change {
                pending.push(&mut part[field]);
            }
        }
    }
    for key in pending {
        names.replace(key)?;
    }
    Ok(body)
}
