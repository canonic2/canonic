//! One-shot Android inspection and guarded replacement with bounded owned cleanup.
use super::{Android, helper::Helper};
use crate::error::{Error, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;

const FOCUS: Helper = Helper {
    name: "focus",
    dex: include_bytes!(concat!(env!("OUT_DIR"), "/focus.dex")),
    finishes: false,
};

impl Android {
    pub async fn focused_editable(&self, serial: &str) -> Result<bool> {
        parse(
            &self
                .inspection(serial, "focus", &[], 4096, Duration::from_secs(12))
                .await?,
        )
    }

    pub async fn snapshot(&self, serial: &str) -> Result<serde_json::Value> {
        let bytes = self
            .inspection(
                serial,
                "snapshot",
                &[],
                2 * 1024 * 1024,
                Duration::from_secs(12),
            )
            .await?;
        if bytes.first() == Some(&b'{') {
            parse(&bytes)?;
            return Err(Error::new(
                "PLATFORM_PROTOCOL",
                "Expected an Android tree observation",
            ));
        }
        let mut tree = super::hierarchy(&bytes)?;
        tree["nativeDigest"] = serde_json::json!(native_digest(&bytes)?);
        Ok(tree)
    }

    pub async fn replace_text(
        &self,
        serial: &str,
        proof: &serde_json::Value,
        text: &str,
        timeout: Duration,
    ) -> Result<serde_json::Value> {
        let input = serde_json::to_vec(
            &serde_json::json!({"digest":proof["digest"],"index":proof["index"],"text":text}),
        )
        .map_err(|_| Error::invalid("Invalid replacement request"))?;
        let bytes = self
            .inspection(
                serial,
                "replace",
                &input,
                4096,
                timeout.min(Duration::from_secs(12)),
            )
            .await
            .map_err(|error| {
                Error::new(
                    "OUTCOME_UNKNOWN",
                    "Replacement reply was lost; inspect without replaying text",
                )
                .details(serde_json::json!({"cause":error.code}))
            })?;
        replacement_reply(&bytes)
    }

    async fn inspection(
        &self,
        serial: &str,
        mode: &str,
        request: &[u8],
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        self.helper(serial, &FOCUS, mode, request, max_bytes, timeout)
            .await
    }
}

/// Query proofs cover exposed node content; window identity remains in reference
/// revalidation, but some targets change its number between helper connections.
fn native_digest(bytes: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::new("PLATFORM_PROTOCOL", "Invalid native tree encoding"))?;
    let source = text.find("<hierarchy").map(|start| &text[start..]);
    let (header, remainder) = source
        .and_then(|source| source.split_once('>'))
        .ok_or_else(|| Error::new("PLATFORM_PROTOCOL", "Native query proof is unavailable"))?;
    let body = if header.trim_end().ends_with('/') && remainder.trim().is_empty() {
        ""
    } else {
        remainder
            .trim_end()
            .strip_suffix("</hierarchy>")
            .ok_or_else(|| Error::new("PLATFORM_PROTOCOL", "Native query proof is unavailable"))?
    };
    Ok(crate::hex::encode(&Sha256::digest(body.as_bytes())))
}

fn replacement_reply(bytes: &[u8]) -> Result<serde_json::Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Replacement {
        version: u32,
        completed: Option<bool>,
        code: Option<String>,
    }
    let reply: Replacement = serde_json::from_slice(bytes).map_err(|_| {
        Error::new(
            "OUTCOME_UNKNOWN",
            "Invalid replacement reply; inspect without replaying text",
        )
    })?;
    if reply.version == 1 && reply.completed == Some(true) && reply.code.is_none() {
        return Ok(
            serde_json::json!({"completed":true,"observed":false,"backend":"accessibility_set_text","focusVerified":true}),
        );
    }
    let code = reply
        .code
        .as_deref()
        .filter(|code| {
            reply.version == 1
                && reply.completed.is_none()
                && matches!(
                    *code,
                    "STALE_ELEMENT"
                        | "FOCUS_NOT_PROVEN"
                        | "CAPABILITY_UNAVAILABLE"
                        | "ACTION_REFUSED"
                        | "AUTOMATION_UNAVAILABLE"
                        | "ROOT_UNAVAILABLE"
                        | "CLEANUP_FAILED"
                )
        })
        .unwrap_or("OUTCOME_UNKNOWN");
    Err(Error::new(
        code,
        "Android replacement did not complete; inspect the current field before another action",
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reply {
    version: u32,
    focused_editable: Option<bool>,
    code: Option<String>,
}
fn parse(bytes: &[u8]) -> Result<bool> {
    let reply: Reply = serde_json::from_slice(bytes)
        .map_err(|_| Error::new("PLATFORM_PROTOCOL", "Invalid Android focus probe reply"))?;
    if reply.version != 1 || reply.code.is_some() == reply.focused_editable.is_some() {
        return Err(Error::new(
            "PLATFORM_PROTOCOL",
            "Invalid Android focus probe result",
        ));
    }
    if reply.code.as_deref().is_some_and(|code| {
        !matches!(
            code,
            "AUTOMATION_UNAVAILABLE" | "ROOT_UNAVAILABLE" | "FOCUS_STALE" | "CLEANUP_FAILED"
        )
    }) {
        return Err(Error::new(
            "PLATFORM_PROTOCOL",
            "Unknown Android focus probe error",
        ));
    }
    reply.focused_editable.ok_or_else(|| {
        Error::new(
            if reply.code.as_deref() == Some("CLEANUP_FAILED") {
                "CLEANUP_FAILED"
            } else {
                "UI_UNAVAILABLE"
            },
            "Android focus probe could not complete inspection and cleanup",
        )
        .details(serde_json::json!({"probeCode":reply.code}))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_proofs_ignore_connection_window_numbers_but_not_node_changes() {
        let original =
            b"<hierarchy window-id=\"1\"><node package=\"com.example.acme\"/></hierarchy>";
        let reconnected =
            b"<hierarchy window-id=\"2\"><node package=\"com.example.acme\"/></hierarchy>\n";
        let changed =
            b"<hierarchy window-id=\"2\"><node package=\"com.example.other\"/></hierarchy>";
        assert_eq!(
            native_digest(original).unwrap(),
            native_digest(reconnected).unwrap()
        );
        assert_ne!(
            native_digest(original).unwrap(),
            native_digest(changed).unwrap()
        );
    }
    #[test]
    fn focus_requires_an_explicit_versioned_boolean_without_content() {
        assert!(parse(br#"{"version":1,"focusedEditable":true}"#).unwrap());
        assert!(!parse(br#"{"version":1,"focusedEditable":false}"#).unwrap());
        for reply in [
            br#"{"version":1}"#.as_slice(),
            br#"{"version":2,"focusedEditable":true}"#,
            br#"{"version":1,"focusedEditable":true,"text":"private"}"#,
            br#"{"version":1,"focusedEditable":true,"code":"failed"}"#,
        ] {
            assert_eq!(parse(reply).unwrap_err().code, "PLATFORM_PROTOCOL");
        }
        assert_eq!(
            parse(br#"{"version":1,"code":"CLEANUP_FAILED"}"#)
                .unwrap_err()
                .code,
            "CLEANUP_FAILED"
        );
    }
}
