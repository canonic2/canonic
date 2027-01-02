//! Strict, bounded YAML shared by workflow documents and agent files.
use crate::plan::Error;
use serde::de::DeserializeOwned;

pub(crate) const MAX_SOURCE: usize = 1_048_576;

/// Read one YAML 1.2 document. Errors name `what` and its source line.
pub(crate) fn read<T: DeserializeOwned>(source: &str, what: &str) -> Result<T, Error> {
    if source.len() > MAX_SOURCE {
        return Err(Error::document(format!("{what} exceeds 1 MiB")));
    }
    let options = serde_saphyr::options! {
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        strict_booleans: true, reject_unsupported_tags: true, with_snippet: false,
        budget: serde_saphyr::budget! {
            max_depth:48, max_documents:1, max_nodes:50_000, max_aliases:0,
            max_anchors:0, max_total_scalar_bytes:1_048_576
        },
    };
    serde_saphyr::from_str_with_options(source, options).map_err(|e| {
        Error::at(
            e.location()
                .and_then(|loc| usize::try_from(loc.line()).ok())
                .unwrap_or(1),
            format!("invalid {what}: {e}"),
        )
    })
}
