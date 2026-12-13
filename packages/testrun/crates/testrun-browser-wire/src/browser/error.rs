//! Browser operation errors shared by transport, HTTP and session adapters.
mod failure;
use super::connection;
use serde_json::{Value, json};
#[derive(Debug, thiserror::Error)]
#[error("Browser lifecycle request refused: {code}")]
pub struct Error {
    pub code: &'static str,
    pub partial: Option<Value>,
    #[source]
    cause: Option<Box<dyn std::error::Error + Send + Sync>>,
}
impl Error {
    pub fn with_partial(mut self, partial: Value) -> Self {
        self.partial = Some(partial);
        self
    }

    pub fn caused(
        code: &'static str,
        cause: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            code,
            partial: None,
            cause: Some(Box::new(cause)),
        }
    }

    pub fn with_batch_result(mut self, results: Vec<Value>, cleanup: Option<Value>) -> Self {
        let mut receipt = json!({"completedActions":results.len(),"results":results,"failedIndex":results.len(),"partial":self.partial.take(),"replayed":false});
        if let Some(cleanup) = cleanup {
            receipt["cleanup"] = cleanup;
        }
        if self.code == "AMBIGUOUS_LOCATOR" {
            receipt["hint"] = json!(
                "Narrow the failed step to one element with an exact name, a test ID, or a more specific selector."
            );
        }
        self.partial = Some(receipt);
        self
    }
}
impl From<&'static str> for Error {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            cause: None,
            partial: None,
        }
    }
}
impl From<connection::Error> for Error {
    fn from(error: connection::Error) -> Self {
        let code = match &error {
            connection::Error::Timeout {
                dispatch: connection::Dispatch::NotDispatched,
            } => "NOT_DISPATCHED",
            connection::Error::Lost {
                dispatch: connection::Dispatch::NotDispatched,
            } => "BACKEND_LOST",
            connection::Error::Timeout { .. } | connection::Error::Lost { .. } => "OUTCOME_UNKNOWN",
            connection::Error::Busy => "BACKEND_BUSY",
            connection::Error::Remote(error)
                if error.error["error"]["name"] == "TargetClosedError" =>
            {
                "STALE_REFERENCE"
            }
            connection::Error::Remote(error) if error.error["error"]["name"] == "TimeoutError" => {
                "OUTCOME_UNKNOWN"
            }
            connection::Error::Remote(error)
                if error.error["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("canonic:STALE_REFERENCE")) =>
            {
                "STALE_REFERENCE"
            }
            connection::Error::Remote(error)
                if error.error["error"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("strict mode violation")) =>
            {
                "AMBIGUOUS_LOCATOR"
            }
            connection::Error::Remote(_) => "BROWSER_METHOD_FAILED",
            _ => "BACKEND_PROTOCOL",
        };
        Self::caused(code, error)
    }
}
