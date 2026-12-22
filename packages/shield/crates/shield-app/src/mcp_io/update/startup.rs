//! The path-free explanation of why the inspection worker did not start.
use super::process;
use std::{error::Error, fmt, io};

type Source = Box<dyn Error + Send + Sync>;

/// One failed step. `Display` keeps the underlying error for the server log;
/// [`explain`] gives doctor the step and only a reason that names no path.
#[derive(Debug)]
struct Failure {
    step: &'static str,
    error: Source,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.step, self.error)
    }
}

impl Error for Failure {}

/// Record the step an error stopped, for `map_err`.
pub(super) fn during<E: Into<Source>>(step: &'static str) -> impl FnOnce(E) -> Source {
    move |error| {
        Box::new(Failure {
            step,
            error: error.into(),
        })
    }
}

/// Doctor's account of a failed start.
pub(crate) fn explain(error: &(dyn Error + Send + Sync + 'static)) -> String {
    let Some(failure) = error.downcast_ref::<Failure>() else {
        return "Shield could not prepare the worker".into();
    };
    match reason(failure.error.as_ref()) {
        Some(reason) => format!("{}: {reason}", failure.step),
        None => failure.step.to_owned(),
    }
}

/// An I/O error's kind is fixed text; its message can name a path. The other
/// manager errors are fixed text by contract.
fn reason(error: &(dyn Error + Send + Sync + 'static)) -> Option<String> {
    let kind = |error: &io::Error| error.kind().to_string();
    if let Some(error) = error.downcast_ref::<io::Error>() {
        return Some(kind(error));
    }
    match error.downcast_ref::<process::Error>()? {
        process::Error::Io(error) => Some(kind(error)),
        error => Some(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explanations_name_the_step_and_a_reason_without_paths() {
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "/srv/acme/private");
        for error in [
            during("the worker process could not be started")(denied()),
            during("the worker process could not be started")(process::Error::Io(denied())),
        ] {
            assert_eq!(
                explain(error.as_ref()),
                "the worker process could not be started: permission denied"
            );
            assert!(error.to_string().contains("/srv/acme/private"));
        }
        let long = during("no private socket")(process::Error::PathTooLong);
        assert_eq!(
            explain(long.as_ref()),
            "no private socket: manager socket path is too long"
        );
        let other = during("the worker exited before it was ready")("/srv/acme/private");
        assert_eq!(
            explain(other.as_ref()),
            "the worker exited before it was ready"
        );
    }
}
