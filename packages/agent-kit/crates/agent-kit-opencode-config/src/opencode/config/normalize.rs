//! Review one native configuration conversion before applying its result.
//! Treat both documents and diagnostic details as private data.
use super::{Invalid, LIMIT, Layer, Source, Value, document};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Invalid,
    Unsupported,
    Conflict,
    Removed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub kind: Kind,
    pub path: Vec<String>,
    pub message: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Outcome {
    Normalized {
        encoded: Value,
        diagnostics: Vec<Diagnostic>,
    },
    Rejected {
        diagnostics: Vec<Diagnostic>,
    },
}

/// Retains the host-assigned source and workspace identity. Unknown
/// fields can disappear silently. Review both complete documents even
/// when diagnostics are empty.
pub struct Review {
    original: Layer,
    candidate: Option<Value>,
    diagnostics: Vec<Diagnostic>,
}

impl Review {
    /// Bind a private result to the exact original layer used to produce it.
    /// The caller authenticates this association with a custom transport.
    ///
    /// # Errors
    /// Rejects malformed, duplicate, oversized and unknown result envelopes.
    pub fn parse(original: Layer, response: &str) -> Result<Self, Invalid> {
        if response.len() as u64 > LIMIT {
            return Err(Invalid);
        }
        let value = document::parse_json_value(response, true).map_err(|_| Invalid)?;
        let (candidate, diagnostics) = match serde_json::from_value(value).map_err(|_| Invalid)? {
            Outcome::Normalized {
                encoded,
                diagnostics,
            } if encoded.is_object() => (Some(encoded), diagnostics),
            Outcome::Normalized { .. } => return Err(Invalid),
            Outcome::Rejected { diagnostics } => (None, diagnostics),
        };
        Ok(Self {
            original,
            candidate,
            diagnostics,
        })
    }

    #[must_use]
    pub fn source(&self) -> Source {
        self.original.source
    }

    #[must_use]
    pub fn original(&self) -> &Value {
        self.original.document()
    }

    /// A rejected document has no candidate.
    #[must_use]
    pub fn candidate(&self) -> Option<&Value> {
        self.candidate.as_ref()
    }

    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Recover the input without adopting any changes.
    #[must_use]
    pub fn into_original(self) -> Layer {
        self.original
    }

    /// Apply the candidate in memory only after independent review.
    /// Recheck the schema and effective policy before use.
    ///
    /// # Errors
    /// Refuses a rejected document or an unapproved conversion.
    pub fn accept(self, approve: impl FnOnce(&Self) -> bool) -> Result<Layer, Invalid> {
        if self.candidate.is_none() || !approve(&self) {
            return Err(Invalid);
        }
        Ok(Layer {
            settings: self.candidate.ok_or(Invalid)?,
            ..self.original
        })
    }
}

/// Optional ES module to place alongside a reviewed installation of
/// `@opencode/core` in the application's private runtime.
#[cfg(feature = "sessions")]
pub const RUNNER: &str = include_str!("normalize.mjs");

/// Convert one reviewed layer through a host-configured, confined command
/// running [`RUNNER`]. The selected runtime and imports execute trusted code.
///
/// # Errors
/// Refuses invalid limits, process failures and invalid replies. The
/// original settings, diagnostics and process output stay out of errors.
#[cfg(feature = "sessions")]
pub async fn run(
    original: Layer,
    command: std::process::Command,
    mut limits: crate::sessions::Limits,
) -> Result<Review, Invalid> {
    use crate::sessions::NativeProcess;
    let bytes = serde_json::to_vec(original.document()).map_err(|_| Invalid)?;
    limits.output_bytes = limits.output_bytes.min(LIMIT);
    if bytes.len() as u64 > LIMIT || limits.output_bytes == 0 || limits.record_bytes == 0 {
        return Err(Invalid);
    }
    let (status, response) = NativeProcess::spawn(command.into())
        .map_err(|_| Invalid)?
        .capture(bytes, limits)
        .await
        .map_err(|_| Invalid)?;
    if !status.success() {
        return Err(Invalid);
    }
    Review::parse(
        original,
        std::str::from_utf8(&response).map_err(|_| Invalid)?,
    )
}
