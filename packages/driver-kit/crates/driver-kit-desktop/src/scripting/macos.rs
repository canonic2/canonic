//! Runs `osascript` and `sdef` as bounded processes.
use super::{Language, Script};
use canonic_driver_kit_core::error::{Error, Result};
use canonic_driver_kit_host::process;
use std::time::Duration;

const MAX_OUTPUT: usize = 8 * 1024 * 1024;

pub(super) async fn run(script: &Script, program: &str, input: &[u8]) -> Result<String> {
    let language = match script.language {
        Language::AppleScript => "AppleScript",
        Language::JavaScript => "JavaScript",
    };
    // `o` prints a script's error to standard output, apart from what it logs.
    let style = if script.literal { "so" } else { "ho" };
    let mut args = vec!["-l", language, "-s", style, program];
    args.extend(script.arguments.iter().map(String::as_str));
    // osascript ends its output with one line break of its own.
    let limit = MAX_OUTPUT + 1;
    let output = process::run_reply("/usr/bin/osascript", &args, input, script.timeout, limit)
        .await
        .map_err(failed)?;
    let mut text = text(output)?;
    if text.ends_with('\n') {
        text.pop();
    }
    Ok(text)
}

pub(super) async fn dictionary(application: &str, timeout: Duration) -> Result<String> {
    text(process::run_diagnostic("/usr/bin/sdef", &[application], timeout, MAX_OUTPUT).await?)
}

fn text(output: process::Output) -> Result<String> {
    String::from_utf8(output.bytes)
        .map_err(|_| Error::new("INVALID_OUTPUT", "the tool did not return text"))
}

/// Report what the script said instead of the exit status of `osascript`.
fn failed(error: Error) -> Error {
    let message = error
        .details
        .as_ref()
        .and_then(|details| details["output"].as_str());
    match message {
        Some(message) => {
            let message = message.trim_end();
            Error::new("SCRIPT_FAILED", "the script returned an error")
                .details(serde_json::json!({"message": message, "number": number(message)}))
        }
        None => error,
    }
}

/// `osascript` ends an error with its number, as in `Not authorized. (-1743)`.
fn number(message: &str) -> Option<i64> {
    let (_, number) = message.strip_suffix(')')?.rsplit_once('(')?;
    number.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::number;

    #[test]
    fn script_error_numbers_come_from_the_end_of_the_message() {
        let text = "0:5: execution error: Not authorized (to send 7). (-1743)";
        assert_eq!(number(text), Some(-1743));
        assert_eq!(number("execution error: see (the log)"), None);
        assert_eq!(number("execution error"), None);
    }
}
