//! Portable owned plugin bytes and the project MCP entry; other plugins stay
//! owned by the host/user.
use crate::{agents::setup::HookGroups, review::Error};
use serde_json::{Value, json};

pub(super) fn plugin() -> String {
    let transport = include_str!("../../../../../adapters/src/modules/process-transport/index.mjs")
        .replace(
            "export async function transport",
            "async function transport",
        );
    let json = include_str!("../../../../../adapters/src/modules/enforcement-response/json.mjs")
        .replace("export function parseJSON", "function parseJSON");
    let plugin = include_str!("../../../../../adapters/src/modules/opencode/index.mjs")
        .replace(
            "import { transport } from '../process-transport/index.mjs';\n",
            "",
        )
        .replace(
            "import { parseJSON } from '../enforcement-response/json.mjs';\n",
            "",
        );
    format!("// Shield owned OpenCode plugin; protocol 1.\n{transport}\n{json}\n{plugin}")
}

/// The plugin earlier releases published, which supports `OpenCode` 1 only.
const EARLIER_PLUGIN: &str = "53dbf512adbf8c2dcd26ece837b7c4d50008cef0bbf02fcfde56656f359b031d";

pub(super) fn digest(source: &str) -> String {
    use std::fmt::Write;
    let mut hash = String::with_capacity(64);
    for byte in ring::digest::digest(&ring::digest::SHA256, source.as_bytes()).as_ref() {
        write!(hash, "{byte:02x}").expect("writing to a string");
    }
    hash
}

/// Whether a Hub definition's `plugin` is the source of, or the reference to,
/// the earlier plugin.
pub(crate) fn earlier(value: &Value) -> bool {
    value.as_str().map_or_else(
        || *value == json!({"adapter":"shield-opencode-v1","sha256":EARLIER_PLUGIN}),
        |source| digest(source) == EARLIER_PLUGIN,
    )
}

/// Whether Shield generated a Hub definition's `plugin`.
pub(crate) fn generated(value: &Value) -> bool {
    value.as_str() == Some(&plugin()) || earlier(value)
}

fn source(groups: &HookGroups) -> Result<Option<&str>, Error> {
    let mut source = None;
    for group in groups.values() {
        let text = group["source"]
            .as_str()
            .filter(|_| group["protocol_version"] == 1)
            .ok_or(Error::Invalid("invalid owned OpenCode plugin"))?;
        if source.is_some_and(|source| source != text) {
            return Err(Error::Invalid("inconsistent owned OpenCode plugin"));
        }
        source = Some(text);
    }
    Ok(source)
}

pub(super) fn capture(actual: Option<&str>, expected: &HookGroups) -> Result<HookGroups, Error> {
    let actual = actual.filter(|source| !source.trim().is_empty());
    if actual.is_none() {
        return Ok(HookGroups::new());
    }
    if actual != source(expected)? {
        return Err(Error::Invalid(
            "OpenCode Shield plugin is unowned or manually changed",
        ));
    }
    Ok(expected.clone())
}

pub(super) fn merge(
    actual: Option<&str>,
    old: &HookGroups,
    new: &HookGroups,
) -> Result<String, Error> {
    capture(actual, old)?;
    Ok(source(new)?.unwrap_or_default().into())
}

const V2_SHIELD: &str = "OpenCode already defines a server named shield under mcp.servers, which it would use instead; remove or rename it";

fn defines_v2_shield(value: &Value) -> bool {
    value["mcp"]["servers"].get("shield").is_some()
}

pub(super) fn diagnose_mcp(source: &str, diagnostics: &mut Vec<&'static str>) {
    if document(Some(source)).is_ok_and(|value| defines_v2_shield(&value)) {
        diagnostics.push(V2_SHIELD);
    }
}

fn document(source: Option<&str>) -> Result<Value, Error> {
    let value = super::super::setup::parse(source)?;
    if !value.is_object() || value.get("mcp").is_some_and(|value| !value.is_object()) {
        return Err(Error::Invalid("OpenCode requires an object mcp map"));
    }
    Ok(value)
}
pub(super) fn has_mcp(source: &str) -> Result<bool, Error> {
    Ok(document(Some(source))?["mcp"].get("shield").is_some())
}

pub(super) fn borrow_mcp(
    source: &str,
    binary: &std::path::Path,
    root: &std::path::Path,
) -> Result<Option<String>, Error> {
    let value = document(Some(source))?;
    let Some(entry) = value["mcp"].get("shield") else {
        return Ok(None);
    };
    // These are complete generated launchers, not basename or flag scans.
    // Extra environment, disabled entries, remote servers and wrappers refuse.
    for command in [Some("shield"), binary.to_str()].into_iter().flatten() {
        for project in [Some("."), root.to_str()].into_iter().flatten() {
            let command: Vec<_> = std::iter::once(command.to_owned())
                .chain(super::super::setup::serve_args_for_project(
                    root, "opencode", project,
                ))
                .collect();
            if entry == &json!({"type":"local","command":command,"enabled":true}) {
                return Ok(Some(entry.to_string()));
            }
        }
    }
    Ok(None)
}
pub(super) fn merge_mcp(
    actual: Option<&str>,
    old: Option<&str>,
    new: Option<&str>,
) -> Result<String, Error> {
    let mut value = document(actual)?;
    let decode = |source: &str| {
        crate::json::parse(source.as_bytes())
            .map_err(|_| Error::Invalid("invalid owned OpenCode MCP entry"))
    };
    let old = old.map(decode).transpose()?;
    let new = new.map(decode).transpose()?;
    if new.is_some() && defines_v2_shield(&value) {
        return Err(Error::Invalid(V2_SHIELD));
    }
    let map = value
        .as_object_mut()
        .expect("checked object")
        .entry("mcp")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("checked mcp map");
    if map
        .get("shield")
        .is_some_and(|actual| Some(actual) != old.as_ref())
    {
        return Err(Error::Invalid(
            "OpenCode Shield MCP entry is unowned or manually changed",
        ));
    }
    map.remove("shield");
    if let Some(new) = new {
        map.insert("shield".into(), new);
    }
    if map.is_empty() {
        value.as_object_mut().expect("checked object").remove("mcp");
    }
    serde_json::to_string_pretty(&value)
        .map(|value| format!("{value}\n"))
        .map_err(|_| Error::Invalid("OpenCode MCP encoding"))
}
