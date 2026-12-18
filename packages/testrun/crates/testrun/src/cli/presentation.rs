//! Developer-facing settled output and explicit machine envelopes; no product operations.
mod document;
use crate::error::{Error, Result};
use canonic_tui_kit::output::{Block, Document};
use serde_json::{Value, json};
use std::io::{self, IsTerminal, Write};

pub(super) fn line(message: &str) -> Result<()> {
    writeln!(
        io::stdout().lock(),
        "{}",
        canonic_tui_kit::output::sanitize(message)
    )
    .map_err(output_error)
}

fn page_hint(value: &Value) -> Result<()> {
    if let Some(hint) = crate::pagination::human::hint(std::env::args(), value) {
        line(&hint)?;
    }
    Ok(())
}

pub(super) fn program(value: &Value) -> Result<()> {
    let target = value["targetId"].as_str().unwrap_or_default();
    let state = value["state"].as_str().unwrap_or("connected");
    line(&format!(
        "{target} · {state} · {} isolation",
        value["isolation"]["tier"].as_str().unwrap_or("unknown")
    ))?;
    let output = &value["output"];
    for entry in output["entries"].as_array().into_iter().flatten() {
        let source = entry["source"].as_str().unwrap_or("output");
        let text = entry["text"].as_str().unwrap_or_default().trim_end();
        line(&format!("{source} · {text}"))?;
    }
    if output["more"] == true || output["truncatedBefore"] == true {
        line("Partial output. Use observe for the transcript.")?;
    }
    let exit = &value["exit"];
    if exit["code"].is_number()
        && exit["killed"] == false
        && ["leftovers", "violations"]
            .iter()
            .all(|key| exit[key].as_array().is_some_and(Vec::is_empty))
    {
        line(&format!("Exit code {}", exit["code"]))?;
    } else if !exit.is_null() {
        line(&format!("Exit {exit}"))?;
    }
    Ok(())
}

pub(super) fn targets(value: &Value) -> Result<()> {
    let rows = value["targets"].as_array().expect("target list");
    if rows.is_empty() {
        line("No matching mobile targets.")?;
        for missing in value["unavailable"].as_array().into_iter().flatten() {
            line(&format!(
                "{} · {}",
                missing["kind"], missing["error"]["message"]
            ))?;
        }
    }
    for target in rows {
        line(&format!(
            "{}  {}  {}  {}",
            target["name"].as_str().unwrap_or_default(),
            target["kind"].as_str().unwrap_or_default(),
            target["state"].as_str().unwrap_or_default(),
            target["targetId"].as_str().unwrap_or_default()
        ))?;
    }
    page_hint(value)
}

pub(super) fn projects(value: &Value) -> Result<()> {
    let rows = value["projects"].as_array().expect("project list");
    let candidates = value["candidates"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if rows.is_empty() && candidates.is_empty() {
        line("No projects found.")?;
    }
    for project in rows {
        let name = project["project"].as_str().unwrap_or_default();
        if project["valid"] == false {
            line(&format!("{name} · {}", project["error"]["message"]))?;
        } else {
            let profiles = project["profiles"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|id| match project["builds"][id].as_str() {
                    Some(kind) => format!("{id} ({kind} build)"),
                    None => id.to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            line(&format!(
                "{name} · {}  {profiles}",
                project["kind"].as_str().unwrap_or_default()
            ))?;
        }
    }
    for app in candidates {
        line(&format!(
            "{} · {} (detected)",
            app["path"].as_str().unwrap_or_default(),
            app["kind"].as_str().unwrap_or_default()
        ))?;
    }
    if value["warnings_total"].as_u64().unwrap_or_default() > 0
        || value["incompleteManifests"] == true
    {
        line("Discovery incomplete. Use --json for details.")?;
    }
    page_hint(value)
}

pub fn print_error(error: &Error, machine: bool) -> io::Result<()> {
    if reported(error) || (machine && result_printed(error)) {
        return Ok(());
    }
    write_error(
        &mut io::stderr().lock(),
        error,
        machine,
        width(io::stderr().is_terminal()),
    )
}

fn write_error(
    output: &mut impl Write,
    error: &Error,
    machine: bool,
    width: u16,
) -> io::Result<()> {
    if machine {
        return writeln!(output, "{}", json!({"error":error}));
    }
    let mut doc = Document(vec![Block::Heading(format!(
        "{}: {}",
        error.code, error.message
    ))]);
    if let Some(details) = &error.details {
        document::append(&mut doc, "Details", details);
    }
    output.write_all(doc.render(width).as_bytes())
}

pub(super) fn print_result(value: Value, machine: bool, title: &str) -> Result<()> {
    if value["batch"] == true {
        if machine {
            writeln!(io::stdout().lock(), "{value}").map_err(output_error)?;
        } else {
            let text = crate::batch::render(title, &value);
            io::stdout()
                .lock()
                .write_all(text.as_bytes())
                .map_err(output_error)?;
        }
        if value["failed"].as_u64().is_some_and(|n| n > 0) {
            return Err(Error::new(
                "CLI_RESULT_FAILED",
                "One or more batch items failed",
            ));
        }
        return Ok(());
    }
    if !machine && io::stdout().is_terminal() {
        let text = document::result(title, &value)
            .render_with(width(true), canonic_tui_kit::runtime::profile::detect());
        io::stdout()
            .lock()
            .write_all(text.as_bytes())
            .map_err(output_error)?;
    } else {
        write_result(
            &mut io::stdout().lock(),
            &value,
            machine,
            title,
            width(io::stdout().is_terminal()),
        )
        .map_err(output_error)?;
    }
    if value["ok"] == false || value.get("isError").and_then(Value::as_bool) == Some(true) {
        Err(Error::new(
            "CLI_RESULT_FAILED",
            "The command reported a failed result",
        ))
    } else {
        if !machine && let Some(hint) = crate::pagination::human::hint(std::env::args(), &value) {
            writeln!(io::stdout().lock(), "{hint}").map_err(output_error)?;
        }
        Ok(())
    }
}

const KEYBOARD_NOTICE: &str = "Notice: typing attached a hardware keyboard, so iOS hides the on-screen keyboard until disconnect. Screens with a focused field now show no keyboard. To test with it visible, disconnect and connect again with --control-path xctest.";

/// Tells a human or agent reading the terminal, once per attachment, that
/// later screens are captured without the on-screen keyboard.
pub(super) fn print_keyboard_notice(value: &Value, machine: bool) -> Result<()> {
    if machine || !keyboard_just_attached(value) {
        return Ok(());
    }
    writeln!(io::stderr().lock(), "{KEYBOARD_NOTICE}").map_err(output_error)
}

fn keyboard_just_attached(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.get("hardwareKeyboardJustAttached") == Some(&Value::Bool(true))
                || map.values().any(keyboard_just_attached)
        }
        Value::Array(items) => items.iter().any(keyboard_just_attached),
        _ => false,
    }
}

fn write_result(
    output: &mut impl Write,
    value: &Value,
    machine: bool,
    title: &str,
    width: u16,
) -> io::Result<()> {
    if machine {
        writeln!(output, "{value}")
    } else {
        output.write_all(document::result(title, value).render(width).as_bytes())
    }
}

fn reported(error: &Error) -> bool {
    error.code == "CLI_RESULT_FAILED"
}

/// Whether the command already printed its full result, such as a failed
/// suite's report. `--json` promises one document, so the error that only
/// sets the exit status adds none; a person still reads its summary line.
fn result_printed(error: &Error) -> bool {
    error
        .details
        .as_ref()
        .is_some_and(|details| details["reported"] == true)
}
pub fn broken_pipe(error: &Error) -> bool {
    error.code == "CLI_OUTPUT_CLOSED"
}
pub(super) fn output_error(error: io::Error) -> Error {
    Error::new(
        if error.kind() == io::ErrorKind::BrokenPipe {
            "CLI_OUTPUT_CLOSED"
        } else {
            "HOST_IO"
        },
        "Cannot write CLI output",
    )
    .details(json!({"cause":error.to_string()}))
}
fn width(terminal: bool) -> u16 {
    if terminal {
        canonic_tui_kit::runtime::terminal_size().map_or(80, |(width, _)| width)
    } else {
        80
    }
}

/// Announce real work without acquiring input or claiming that interruption cancels it.
pub(super) async fn work<F>(title: &str, machine: bool, future: F) -> Result<Value>
where
    F: std::future::Future<Output = Result<Value>>,
{
    let visible = !machine && io::stderr().is_terminal();
    let started = std::time::Instant::now();
    tokio::pin!(future);
    if visible {
        tokio::select! {
            result = &mut future => return result,
            () = tokio::time::sleep(std::time::Duration::from_millis(300)) => {}
        }
        writeln!(
            io::stderr().lock(),
            "Working: {}",
            canonic_tui_kit::output::sanitize(title)
        )
        .map_err(output_error)?;
    }
    let result = future.await;
    if visible {
        let outcome = match &result {
            Ok(value) if value["ok"] == false => "Failed",
            Ok(_) => "Finished",
            Err(error) if error.code == "SETUP_CANCELLED" => "Cancelled",
            Err(_) => "Failed",
        };
        let written = writeln!(
            io::stderr().lock(),
            "{outcome}: {} ({:.1}s)",
            canonic_tui_kit::output::sanitize(title),
            started.elapsed().as_secs_f64()
        );
        if result.is_ok() {
            written.map_err(output_error)?;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn machine_results_and_all_errors_preserve_complete_envelopes() {
        let value = json!({"targets":[{"targetId":"simulator:Acme"}],"unavailable":[]});
        let mut bytes = Vec::new();
        write_result(&mut bytes, &value, true, "Targets", 20).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), value);
        for code in [
            "SIGNING_PREFERENCE_INVALID",
            "HOST_IO",
            "RUNNER_BUILD_FAILED",
            "SETUP_CANCELLED",
        ] {
            bytes.clear();
            let error = Error::new(code, "Refused").details(json!({"cause":"terminal unavailable","manualAction":"Run setup explicitly","log":"/tmp/acme.log"}));
            write_error(&mut bytes, &error, true, 20).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"error":error})
            );
            bytes.clear();
            write_error(&mut bytes, &error, false, 80).unwrap();
            let human = String::from_utf8(bytes.clone()).unwrap();
            assert!(
                human.contains("terminal unavailable")
                    && human.contains("Run setup explicitly")
                    && human.contains("/tmp/acme.log")
            );
        }
    }
    #[test]
    fn keyboard_notice_follows_only_a_new_attachment_in_any_action_result() {
        let attached = json!({"actionOutcomes":[{"state":"completed"},{"result":{"hardwareKeyboardAttached":true,"hardwareKeyboardJustAttached":true}}]});
        assert!(keyboard_just_attached(&attached));
        let reused = json!({"actionOutcomes":[{"result":{"hardwareKeyboardAttached":true,"hardwareKeyboardJustAttached":false}}]});
        assert!(!keyboard_just_attached(&reused));
        assert!(!keyboard_just_attached(&json!({"state":"completed"})));
    }
    #[test]
    fn human_text_is_inert_and_write_failures_are_returned() {
        let value = json!({"name":"Acme\u{1b}]52;c;secret\u{7}","state":"partial","cleanup":{"nextAction":"retry"}});
        let mut bytes = Vec::new();
        write_result(&mut bytes, &value, false, "Status", 40).unwrap();
        let human = String::from_utf8(bytes).unwrap();
        assert!(!human.contains('\x1b') && !human.contains("secret"));
        assert!(human.contains("partial") && human.contains("retry"));
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let error = write_result(&mut Closed, &value, true, "Status", 80).unwrap_err();
        assert!(broken_pipe(&output_error(error)));
    }
}
