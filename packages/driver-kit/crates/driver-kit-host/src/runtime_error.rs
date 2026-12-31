//! Preserve mapping from process runtime failures to product errors.
use crate::error::Error;
use canonic_supervisor_kit as runtime;
use serde_json::{Value, json};
use std::path::Path;
pub fn absent() -> Error {
    Error::new("OWNER_ABSENT", "The manager is not running")
}
pub fn draining() -> Error {
    let mut error = Error::new(
        "OWNER_DRAINING",
        "The manager is draining: it finishes its work, releases its devices and retires",
    )
    .details(json!({"admitted":false,"nextAction":"status"}));
    error.retryable = true;
    error
}
pub fn overloaded() -> Error {
    let mut error = Error::new("OVERLOADED", "The manager's connection capacity is full")
        .details(json!({"admitted":false,"dispatched":false}));
    error.retryable = true;
    error
}
pub fn unavailable() -> Error {
    let mut error = Error::new(
        "OWNER_UNAVAILABLE",
        "The manager could not be reached; check its log in the data root",
    )
    .details(json!({"retryable":true}));
    error.retryable = true;
    error
}
pub fn exited(status: std::process::ExitStatus, log: &Path) -> Error {
    Error::new(
        "OWNER_FAILED",
        format!("The manager exited before it was ready ({status}); see its log"),
    )
    .details(json!({"log":log}))
}
pub fn outcome_unknown(request_id: &Value) -> Error {
    Error::new(
        "OUTCOME_UNKNOWN",
        "The manager admitted this request but its reply was lost; check status before repeating it",
    )
    .details(json!({"requestId":request_id}))
}
/// A lost reply from a process that has exited: the outcome is still unknown,
/// and its log is where the cause is recorded.
pub fn outcome_lost_to_exit(request_id: &Value, log: &Path) -> Error {
    Error::new(
        "OUTCOME_UNKNOWN",
        "The process serving this request exited before replying; its log may name the cause. Check status before repeating the request",
    )
    .details(json!({"requestId":request_id,"cause":"process_exited","log":log}))
}
pub fn failure(error: &runtime::Error) -> Error {
    match error {
        runtime::Error::Absent => absent(),
        runtime::Error::Draining => draining(),
        runtime::Error::Capacity => overloaded(),
        runtime::Error::Starting | runtime::Error::StaleManager => unavailable(),
        runtime::Error::OutcomeUnknown(id) => outcome_unknown(&json!(id)),
        runtime::Error::Incompatible => Error::new(
            "OWNER_INCOMPATIBLE",
            "The running manager uses another protocol; retire it when empty or drain it",
        )
        .details(json!({"admitted":false})),
        runtime::Error::Unsupported => Error::new(
            "UNSUPPORTED_HOST",
            "The Testrun manager requires macOS, Linux or Windows",
        ),
        runtime::Error::Peer | runtime::Error::PrivatePath => Error::new(
            "UNAUTHORIZED",
            "The manager's data root or socket is not private to this user",
        ),
        runtime::Error::PathTooLong => Error::new(
            "INVALID_ARGUMENT",
            "The data root path is too long for a manager socket, whose full path must stay under 104 bytes on macOS or 108 on Linux and Windows. Set TESTRUN_DATA_ROOT to a shorter private folder",
        ),
        runtime::Error::AlreadyRunning => {
            Error::new("OWNER_RUNNING", "Another manager serves this data root")
        }
        runtime::Error::Io(_) => manager_io_error(),
        #[cfg(unix)]
        runtime::Error::Unix(_) => manager_io_error(),
        _ => Error::new("OWNER_PROTOCOL", format!("Manager failure: {error}")),
    }
}
fn manager_io_error() -> Error {
    Error::new(
        "HOST_ACCESS_REQUIRED",
        "Cannot reach the manager socket; grant this command local socket access",
    )
    .details(json!({"requiresHostAccess":true}))
}
