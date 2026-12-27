//! Prepared legacy visibility and stateless catalog/revision-bound tool cursors.
use super::{Catalog, ResultSchema, Tool};
use crate::rpc::{self, RpcError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Tools per wire page; consumers must treat page size as server-selected.
pub const PAGE_SIZE: usize = 64;
/// Maximum accepted opaque tool cursor bytes.
pub const MAX_CURSOR_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Pages {
    legacy: Vec<usize>,
    model: Vec<usize>,
    legacy_model: Vec<usize>,
    pub(super) digest: String,
    all: Option<Vec<usize>>,
}

pub(super) fn digest(value: &(impl serde::Serialize + ?Sized)) -> String {
    /// Streams serialized bytes into the digest; SHA-256 has no `io::Write` of its own.
    struct Hashing(Sha256);
    impl std::io::Write for Hashing {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut hashing = Hashing(Sha256::new());
    // The digest writer streams metadata directly; no second catalog tree or buffer.
    serde_json::to_writer(&mut hashing, value)
        .expect("Tool fields are JSON-safe and the SHA-256 writer is infallible");
    crate::content::hex(&hashing.0.finalize())
}

impl Pages {
    pub(super) fn new(tools: &[Tool], outputs: &[ResultSchema]) -> Self {
        Self {
            model: tools
                .iter()
                .enumerate()
                .filter_map(|(i, tool)| {
                    (!tool.ui.as_ref().is_some_and(crate::ToolUi::app_only)).then_some(i)
                })
                .collect(),
            legacy_model: outputs
                .iter()
                .enumerate()
                .filter_map(|(i, output)| {
                    (output.legacy && !tools[i].ui.as_ref().is_some_and(crate::ToolUi::app_only))
                        .then_some(i)
                })
                .collect(),
            legacy: outputs
                .iter()
                .enumerate()
                .filter_map(|(i, output)| output.legacy.then_some(i))
                .collect(),
            digest: digest(tools),
            all: None,
        }
    }

    pub(super) fn filtered(&self, enabled: &[bool], scope: &str) -> Self {
        let filter = |indices: &[usize]| indices.iter().copied().filter(|i| enabled[*i]).collect();
        let all: Vec<_> = (0..enabled.len()).filter(|i| enabled[*i]).collect();
        Self {
            legacy: filter(&self.legacy),
            model: filter(&self.model),
            legacy_model: filter(&self.legacy_model),
            digest: digest(&(&self.digest, scope, &all)),
            all: Some(all),
        }
    }

    pub(super) fn indices(&self, version: &str, apps: bool) -> Option<&[usize]> {
        match (version != crate::modern::PROTOCOL_VERSION, apps) {
            (true, true) => Some(&self.legacy),
            (true, false) => Some(&self.legacy_model),
            (false, false) => Some(&self.model),
            (false, true) => self.all.as_deref(),
        }
    }

    pub(super) fn page(
        &self,
        catalog: &Catalog,
        params: &Value,
        version: &str,
        apps: bool,
        identity: Option<&str>,
    ) -> Result<Value, RpcError> {
        if !rpc::only(params, &["cursor", "_meta"]) {
            return Err(invalid());
        }
        let view = self.indices(version, apps);
        let count = view.map_or(catalog.tools.len(), <[usize]>::len);
        let scope = if apps { "apps:" } else { "model:" };
        let digest = identity.unwrap_or(&self.digest);
        let prefix = format!("tools:{digest}:{version}:{scope}");
        let start = match params.get("cursor") {
            None => 0,
            Some(Value::String(cursor)) if cursor.len() <= MAX_CURSOR_BYTES => {
                let offset = cursor.strip_prefix(&prefix).ok_or_else(invalid)?;
                let index = offset.parse::<usize>().map_err(|_| invalid())?;
                if index == 0
                    || index >= count
                    || !index.is_multiple_of(PAGE_SIZE)
                    || offset != index.to_string()
                {
                    return Err(invalid());
                }
                index
            }
            _ => return Err(invalid()),
        };
        let end = start.saturating_add(PAGE_SIZE).min(count);
        let tools: Vec<&Tool> = (start..end)
            .map(|index| {
                #[cfg(test)]
                crate::test_work::record(|counts| counts.page_definitions += 1);
                &catalog.tools[view.map_or(index, |view| view[index])]
            })
            .collect();
        let mut result = json!({"tools":tools});
        if end < count {
            result["nextCursor"] = json!(format!("{prefix}{end}"));
        }
        Ok(result)
    }
}

fn invalid() -> RpcError {
    RpcError::new(
        rpc::INVALID_PARAMS,
        "Invalid tool listing parameters or cursor",
    )
}

#[cfg(test)]
mod tests;
