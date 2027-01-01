//! Results of a single operation and its delivery status.
use super::contract::Reference;
#[derive(Debug, Default)]
pub struct Reading {
    pub text: Option<String>,
    pub count: Option<u64>,
    pub truncated: bool,
    pub url: Option<String>,
    pub observation: Option<Reference>,
}

#[derive(Debug)]
pub struct Dialog {
    pub reference: Reference,
    pub message: String,
}

#[derive(Debug)]
pub struct Download<A> {
    pub reference: Reference,
    pub state: DownloadState<A>,
}

#[derive(Debug)]
pub enum DownloadState<A> {
    Pending,
    Complete(A),
    Failed(String),
}

/// Portable results used for sequencing, plus the host's native output for
/// operations such as tracing and profiling.
#[derive(Debug)]
pub enum Reply<Output, Artifact> {
    Done,
    Frame(Reference),
    Pages(Vec<Reference>),
    Reading(Reading),
    Screenshot(Vec<u8>),
    Fixture(Reference),
    Downloads(Vec<Download<Artifact>>),
    Native(Output),
}

/// A browser request that did not succeed.
#[derive(Debug)]
pub struct Refusal {
    pub code: String,
    /// Whether the page may have received the input.
    pub uncertain: bool,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "browser action refused ({})", self.code)
    }
}

impl std::error::Error for Refusal {}

impl Refusal {
    #[must_use]
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            uncertain: false,
        }
    }

    #[must_use]
    pub fn uncertain(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            uncertain: true,
        }
    }

    /// Adds to `message` that input may have been sent.
    #[must_use]
    pub fn qualify(&self, mut message: String) -> String {
        if self.uncertain {
            message.push_str("; the page may have received part of the input");
        }
        message
    }

    /// Whether the page replaced its document before anything happened, so
    /// the request can be made again.
    #[must_use]
    pub fn replaced(&self) -> bool {
        !self.uncertain
            && matches!(
                self.code.as_str(),
                "DOCUMENT_CHANGED"
                    | "STALE_REFERENCE"
                    | "STALE_INPUT_OBSERVATION"
                    | "INPUT_OBSERVATION_STALE"
            )
    }
}
