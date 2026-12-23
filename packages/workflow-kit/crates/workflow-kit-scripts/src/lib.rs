//! Literal script wrappers and the return-value protocol.
//!
//! Hosts place [`Prepared::source`] in a private file of the given extension,
//! run the selected interpreter with that file as its sole argument, and
//! pipe [`Prepared::stdin`] to it. Only decode a successful process. A random
//! record tag separates JSON from logs. It is framing, never authentication.
pub use canonic_workflow_kit_core::Language;
use canonic_workflow_kit_core::{MAX_DATA, cost};
use serde_json::{Value, json};

const NODE: &str = include_str!("script/node.cjs");
const PYTHON: &str = include_str!("script/python.py");

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("script input must be a JSON object")]
    Input,
    #[error("invalid, missing or duplicate script result")]
    Result,
    #[error("script input or output exceeds the size limit")]
    Limit,
}

/// A program file and a separate data stream. Do not log stdin.
pub struct Prepared {
    pub extension: &'static str,
    pub source: String,
    pub stdin: Vec<u8>,
    marker: Option<String>,
}

pub struct Output {
    pub result: Value,
    pub stdout: Vec<u8>,
}

impl Prepared {
    /// Use a fresh host-generated nonce per invocation. Source is never templated.
    ///
    /// # Errors
    /// Rejects non-object input and oversized scripts or payloads.
    pub fn new(
        language: Language,
        source: &str,
        input: &Value,
        nonce: u128,
    ) -> Result<Self, Error> {
        if !input.is_object() {
            return Err(Error::Input);
        }
        if source.len() > 1_048_576 || cost(input).is_err() {
            return Err(Error::Limit);
        }
        let (extension, wrapper) = match language {
            Language::Node => ("cjs", NODE),
            Language::Python => ("py", PYTHON),
            Language::Shell => ("sh", ""),
        };
        let marker = (language != Language::Shell).then(|| format!("\u{1e}{nonce:032x}:"));
        let stdin = match &marker {
            Some(tag) => serde_json::to_vec(&json!({"tag":tag,"input":input})),
            None => serde_json::to_vec(input),
        }
        .map_err(|_| Error::Input)?;
        Ok(Self {
            extension,
            source: format!("{source}\n{wrapper}"),
            stdin,
            marker,
        })
    }

    /// Decode one structured return, preserving all ordinary stdout bytes.
    /// A shell script returns its stdout as a string.
    ///
    /// # Errors
    /// Rejects missing, truncated or multiple records and invalid JSON.
    pub fn decode(&self, mut stdout: Vec<u8>) -> Result<Output, Error> {
        if stdout.len() > MAX_DATA {
            return Err(Error::Limit);
        }
        let Some(marker) = &self.marker else {
            let value = String::from_utf8(stdout.clone()).map_err(|_| Error::Result)?;
            return Ok(Output {
                result: Value::String(value),
                stdout,
            });
        };
        let mut positions = stdout
            .windows(marker.len())
            .enumerate()
            .filter_map(|(i, s)| (s == marker.as_bytes()).then_some(i));
        let pos = positions.next().ok_or(Error::Result)?;
        if positions.next().is_some() {
            return Err(Error::Result);
        }
        let start = pos + marker.len();
        let end = start
            + stdout[start..]
                .iter()
                .position(|&b| b == b'\n')
                .ok_or(Error::Result)?;
        let result = serde_json::from_slice(&stdout[start..end]).map_err(|_| Error::Result)?;
        cost(&result).map_err(|_| Error::Limit)?;
        stdout.drain(pos..=end);
        Ok(Output { result, stdout })
    }
}
