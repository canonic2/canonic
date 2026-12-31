//! Local storage and lease failures independent of the host's manager protocol.
use crate::error::Error;
use canonic_supervisor_kit as runtime;

pub fn failure(error: &runtime::Error) -> Error {
    match error {
        runtime::Error::Peer | runtime::Error::PrivatePath => {
            Error::new("UNAUTHORIZED", "The path is not private to this user")
        }
        runtime::Error::PathTooLong => Error::invalid("The local endpoint path is too long"),
        runtime::Error::Unsupported => {
            Error::new("UNSUPPORTED_HOST", "Local storage is unavailable")
        }
        _ => Error::new(
            "HOST_ACCESS_REQUIRED",
            "Cannot access private local storage",
        )
        .details(serde_json::json!({"requiresHostAccess":true})),
    }
}
