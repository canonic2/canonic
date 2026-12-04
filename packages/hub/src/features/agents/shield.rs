//! Shield session-mode presets for agents Hub starts. Hub asks Shield's CLI for
//! a launch token and passes it in the agent's environment; it
//! never reads or writes Shield's state. Shield owns the confirmation that an
//! allowing mode needs, so Hub never answers or skips it.

use crate::workspaces::{Error, Result};
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::path::Path;

pub(crate) const TOKEN_ENV: &str = "SHIELD_LAUNCH_TOKEN";
/// The CLI handoff supplies the token to Hub outside the agent's argv.
pub(crate) const HANDOFF_ENV: &str = "HUB_SHIELD_LAUNCH_REF";

/// The modes `--shield-mode` and `shield_mode` accept.
pub(crate) const MODES: [&str; 4] = ["default", "deny-asks", "allow-asks", "allow-all"];

/// The requested mode when it changes anything: `default` is no preset.
pub(crate) fn preset(mode: Option<&str>) -> Result<Option<String>> {
    match mode {
        None | Some("default") => Ok(None),
        Some(mode) if MODES.contains(&mode) => Ok(Some(mode.to_owned())),
        Some(_) => Err(Error::new(
            "invalid_arguments",
            "shield_mode must be default, deny-asks, allow-asks or allow-all",
        )),
    }
}

/// Whether the mode needs the person's confirmation in Shield's form.
pub(crate) fn loosens(mode: &str) -> bool {
    matches!(mode, "allow-asks" | "allow-all")
}

/// Refuses an allowing preset where Shield's terminal form cannot be shown
/// (an MCP call), naming the terminal command that shows it.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used only by the macOS agent terminal")
)]
pub(crate) fn confirmation_required(command: &str) -> Error {
    let mut error = Error::new(
        "shield_confirmation_required",
        "this Shield mode needs the user's confirmation in Shield's terminal form, which an MCP call cannot show; no agent was started. Ask the user to run terminal_command",
    );
    error
        .context
        .insert("terminal_command".into(), json!(command));
    error
}

/// The `hub agent start` command that shows Shield's form on the person's
/// terminal for the same MCP start request.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used only by the macOS agent terminal")
)]
pub(crate) fn start_command(project: &Path, arguments: &Value, mode: &str) -> String {
    use crate::interface::output::shell_quote;
    let mut command = format!(
        "hub --project {} agent start {}",
        shell_quote(&project.to_string_lossy()),
        shell_quote(arguments["kind"].as_str().unwrap_or_default())
    );
    for (flag, field) in [("-w", "workspace"), ("--model", "model")] {
        if let Some(value) = arguments[field].as_str().filter(|v| !v.is_empty()) {
            command.push(' ');
            command.push_str(flag);
            command.push(' ');
            command.push_str(&shell_quote(value));
        }
    }
    command.push_str(" --shield-mode ");
    command.push_str(mode);
    command
}

/// The environment an MCP `agent_start` with `arguments` adds to the agent's
/// terminal: nothing without a preset, otherwise the launch token. Shield's
/// confirmation for an allowing mode belongs on the person's terminal, which
/// an MCP call cannot show, so it is refused here with the `hub agent start`
/// command for `project` that shows it, after Shield checks enforcement.
#[cfg_attr(
    not(target_os = "macos"),
    allow(dead_code, reason = "used only by the macOS agent terminal")
)]
pub(crate) fn mcp_environment(
    checkout: &Path,
    project: &Path,
    arguments: &Value,
) -> Result<Vec<(String, String)>> {
    let Some(mode) = preset(arguments["shield_mode"].as_str())? else {
        return Ok(Vec::new());
    };
    let mode = mode.as_str();
    let kind = arguments["kind"].as_str().unwrap_or_default();
    match launch_token(kind, mode, checkout, false) {
        Ok(issued) => Ok(vec![issued]),
        Err(error) if error.code == "shield_confirmation_required" => Err(confirmation_required(
            &start_command(project, arguments, mode),
        )),
        Err(error) => Err(error),
    }
}

/// A running host was started outside Hub, so its environment cannot carry
/// a launch token.
pub(crate) fn host_unsupported() -> Error {
    Error::new(
        "shield_mode_unsupported",
        "a Shield mode needs an agent Hub starts itself; omit --host, or start the host with the token from shield session token create",
    )
}

/// Asks Shield for a launch token for `kind` in `mode`. From a person's
/// terminal, an allowing mode shows Shield's confirmation there, the same one
/// `shield enable` and `shield disable` show; declining fails and nothing
/// starts. Otherwise Hub asks with `--json`, and Shield refuses an allowing
/// mode with `shield_confirmation_required`.
pub(crate) fn launch_token(
    kind: &str,
    mode: &str,
    checkout: &Path,
    terminal: bool,
) -> Result<(String, String)> {
    let terminals = terminal.then(|| {
        (
            std::io::stdin().is_terminal(),
            std::io::stderr().is_terminal(),
        )
    });
    token_from(Path::new("shield"), kind, mode, checkout, terminals)
}

fn token_from(
    program: &Path,
    kind: &str,
    mode: &str,
    checkout: &Path,
    terminals: Option<(bool, bool)>,
) -> Result<(String, String)> {
    // Shield's confirmation and explanation go to the person's terminal, so
    // only its standard output, the one `VARIABLE=token` line, is read here.
    let confirm = terminals.is_some() && loosens(mode);
    if confirm {
        // Ask with --json first. Shield never issues an allowing token there
        // and checks enforcement before confirming, so a disabled checkout
        // gets its structured refusal (shield_enforcement_disabled) here
        // instead of only human text on the terminal. Any other refusal than
        // the expected `approval-required` stops before the form.
        match token_from(program, kind, mode, checkout, None) {
            Err(error) if error.code == "shield_confirmation_required" => {}
            Err(error) => return Err(error),
            Ok(_) => {
                return Err(Error::new(
                    "shield_token_refused",
                    "Shield issued an allowing token without its confirmation; no agent was started",
                ));
            }
        }
        if terminals != Some((true, true)) {
            return Err(Error::new(
                "shield_confirmation_required",
                "this Shield mode needs confirmation. Run hub agent start in your own terminal with both stdin and stderr connected to it.",
            ));
        }
    }
    let mut command = std::process::Command::new(program);
    command
        .args([
            "session", "token", "create", "--agent", kind, "--mode", mode,
        ])
        .current_dir(checkout)
        .stdin(std::process::Stdio::null());
    if confirm {
        command.stderr(std::process::Stdio::inherit());
    } else {
        command.arg("--json");
    }
    let output = command.output().map_err(|error| {
        Error::new(
            "shield_unavailable",
            format!("Shield's CLI could not run ({error}); install Shield or omit the Shield mode"),
        )
    })?;
    let value: Value = if confirm {
        Value::Null
    } else {
        serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
    };
    if output.status.success() {
        let issued = if confirm {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .find_map(|line| line.split_once('='))
                .map(|(variable, token)| (variable.to_owned(), token.trim().to_owned()))
        } else {
            value["variable"]
                .as_str()
                .zip(value["value"].as_str())
                .map(|(variable, token)| (variable.to_owned(), token.to_owned()))
        };
        if let Some(issued) =
            issued.filter(|(variable, token)| variable == TOKEN_ENV && !token.is_empty())
        {
            return Ok(issued);
        }
    }
    let code = match (output.status.code(), value["error"]["code"].as_str()) {
        (Some(130), _) => "shield_confirmation_declined",
        (_, Some("approval-required")) => "shield_confirmation_required",
        (_, Some("enforcement-disabled")) => "shield_enforcement_disabled",
        _ => "shield_token_refused",
    };
    let detail = value["error"]["message"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| (!confirm).then(|| String::from_utf8_lossy(&output.stderr).trim().to_owned()))
        .unwrap_or_else(|| "see Shield's message above".to_owned());
    Err(Error::new(
        code,
        format!("Shield did not issue a launch token, so no agent was started: {detail}"),
    ))
}

/// Supply the token to Hub as a launch input, outside the agent's argv.
pub(crate) fn with_token(command: &str, reference: &str) -> Result<String> {
    delimiter(command)
        .map(|_| {
            let reference = crate::interface::output::shell_quote(reference);
            format!("{HANDOFF_ENV}={reference} {command}")
        })
        .ok_or_else(|| {
            Error::new(
                "shield_mode_unsupported",
                "Shield modes apply to agents Shield protects, such as claude and codex",
            )
        })
}

#[cfg(unix)]
fn handoff_directory() -> Result<std::path::PathBuf> {
    use crate::integrations::mcp_auth::{Home, Overrides};
    let home = Home::locate(&Overrides::from_environment()).map_err(|_| handoff_unavailable())?;
    let directory = home.dir().join("state/shield-handoffs");
    home.private_dir(&directory)
        .map_err(|_| handoff_unavailable())?;
    Ok(directory)
}

fn handoff_unavailable() -> Error {
    Error::new(
        "shield_handoff_unavailable",
        "Shield launch handoff is missing, expired, or unavailable; run hub agent start again",
    )
}

#[cfg(unix)]
const HANDOFF_LIFETIME: std::time::Duration = std::time::Duration::from_mins(15);

#[cfg(unix)]
pub(crate) fn stage_handoff(token: &str) -> Result<String> {
    use std::{fs, io::Write};
    let directory = handoff_directory()?;
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("launch-")
            && entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_some_and(|age| age >= HANDOFF_LIFETIME)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    let mut file = tempfile::Builder::new()
        .prefix("launch-")
        .rand_bytes(32)
        .tempfile_in(directory)?;
    file.write_all(token.as_bytes())?;
    file.as_file().sync_all()?;
    let reference = file
        .path()
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or_else(handoff_unavailable)?
        .to_owned();
    file.keep().map_err(|error| error.error)?;
    Ok(reference)
}

#[cfg(not(unix))]
pub(crate) fn stage_handoff(_token: &str) -> Result<String> {
    Err(handoff_unavailable())
}

#[cfg(unix)]
pub(crate) fn consume_handoff(reference: &std::ffi::OsStr) -> Result<String> {
    use std::fs;
    let reference = reference.to_str().ok_or_else(handoff_unavailable)?;
    let suffix = reference
        .strip_prefix("launch-")
        .ok_or_else(handoff_unavailable)?;
    if suffix.len() != 32 || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Err(handoff_unavailable());
    }
    let path = handoff_directory()?.join(reference);
    let age = fs::symlink_metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .ok_or_else(handoff_unavailable)?;
    let token =
        crate::execution::secrets::private_bytes(&path, 1024).map_err(|_| handoff_unavailable())?;
    // Only the caller that removes the handoff can use it.
    fs::remove_file(path).map_err(|_| handoff_unavailable())?;
    if age >= HANDOFF_LIFETIME {
        return Err(handoff_unavailable());
    }
    std::str::from_utf8(&token)
        .map(str::to_owned)
        .map_err(|_| handoff_unavailable())
}

/// The byte offset of the first ` -- ` outside `shell_quote`'s single quotes.
/// A quoted project path or workspace address may itself contain ` -- `.
fn delimiter(command: &str) -> Option<usize> {
    let bytes = command.as_bytes();
    let (mut at, mut quoted) = (0, false);
    while at < bytes.len() {
        match bytes[at] {
            b'\'' => quoted = !quoted,
            b'\\' if !quoted => at += 1,
            b' ' if !quoted && bytes[at..].starts_with(b" -- ") => return Some(at),
            _ => {}
        }
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_normalize_default_and_refuse_unknown_modes() {
        assert_eq!(preset(None).unwrap(), None);
        assert_eq!(preset(Some("default")).unwrap(), None);
        assert_eq!(
            preset(Some("deny-asks")).unwrap().as_deref(),
            Some("deny-asks")
        );
        assert!(preset(Some("everything")).is_err());
        assert!(loosens("allow-all") && loosens("allow-asks") && !loosens("deny-asks"));
    }

    #[test]
    fn shield_token_is_absent_from_cli_launch_arguments() {
        let handoff = with_token(
            "hub --project '/srv/Acme -- Demo' -w 'it'\\''s' -- claude --model m",
            "slt1.a.b",
        )
        .unwrap();
        assert_eq!(
            handoff,
            "HUB_SHIELD_LAUNCH_REF=slt1.a.b hub --project '/srv/Acme -- Demo' -w 'it'\\''s' -- claude --model m"
        );
        assert!(with_token("hub --project '/srv/Acme -- Demo' -w a", "slt1.a.b").is_err());
    }

    #[test]
    fn the_mcp_refusal_names_a_cli_start_for_the_same_request() {
        use clap::Parser;
        let error = confirmation_required(&start_command(
            Path::new("/srv/acme"),
            &json!({"kind":"claude","workspace":"feature a","model":"m","prompt":"Go"}),
            "allow-asks",
        ));
        assert_eq!(error.code, "shield_confirmation_required");
        let command = error.context["terminal_command"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            command,
            "hub --project /srv/acme agent start claude -w 'feature a' --model m --shield-mode allow-asks"
        );
        // The command parses as the start it stands for.
        let words = [
            "hub",
            "--project",
            "/srv/acme",
            "agent",
            "start",
            "claude",
            "-w",
            "feature a",
            "--model",
            "m",
            "--shield-mode",
            "allow-asks",
        ];
        let parsed = crate::interface::cli::Cli::try_parse_from(words).unwrap();
        let crate::interface::cli::Command::Agent { command } = parsed.command else {
            panic!("not an agent command");
        };
        let (tool, input) = command.input().unwrap();
        assert_eq!(tool, "agent_start");
        assert_eq!(input.shield_mode.as_deref(), Some("allow-asks"));
        assert_eq!(input.workspace, "feature a");
    }

    /// A fixture `shield` that prints `stdout`, records its arguments and
    /// exits with `status`.
    #[cfg(unix)]
    fn fake_shield(dir: &Path, stdout: &str, status: u8) -> std::path::PathBuf {
        fake_shield_with_json(dir, None, stdout, status)
    }

    /// As [`fake_shield`], but a `--json` call prints `json` and exits 1, as
    /// Shield refuses an allowing token under `--json`. Only the last call's
    /// arguments are recorded.
    #[cfg(unix)]
    fn fake_shield_with_json(
        dir: &Path,
        json: Option<&str>,
        stdout: &str,
        status: u8,
    ) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let program = dir.join("shield");
        let json_branch = json.map_or(String::new(), |json| {
            format!("case \" $* \" in *' --json '*) printf '%s' '{json}'; exit 1;; esac\n")
        });
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}'\n{json_branch}printf '%s' '{stdout}'\nexit {status}\n",
                dir.join("arguments").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        program
    }

    #[cfg(unix)]
    #[test]
    fn a_token_comes_only_from_shields_structured_result() {
        let dir = tempfile::tempdir().unwrap();
        let issued = fake_shield(
            dir.path(),
            r#"{"schema_version":1,"variable":"SHIELD_LAUNCH_TOKEN","value":"slt1.a.b"}"#,
            0,
        );
        // A tightening mode never needs a form, even from a terminal.
        for terminal in [None, Some((true, true))] {
            assert_eq!(
                token_from(&issued, "claude", "deny-asks", dir.path(), terminal).unwrap(),
                ("SHIELD_LAUNCH_TOKEN".into(), "slt1.a.b".into())
            );
            assert_eq!(
                std::fs::read_to_string(dir.path().join("arguments"))
                    .unwrap()
                    .trim(),
                "session token create --agent claude --mode deny-asks --json"
            );
        }
        let refused = fake_shield(
            dir.path(),
            r#"{"schema_version":1,"error":{"code":"invalid","message":"no terminal"}}"#,
            1,
        );
        let error = token_from(&refused, "claude", "deny-asks", dir.path(), None).unwrap_err();
        assert_eq!(error.code, "shield_token_refused");
        assert!(error.message.contains("no terminal"), "{}", error.message);
        assert_eq!(
            token_from(
                &dir.path().join("missing"),
                "claude",
                "deny-asks",
                dir.path(),
                None
            )
            .unwrap_err()
            .code,
            "shield_unavailable"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_allowing_mode_confirms_on_the_terminal_and_is_refused_over_json() {
        let dir = tempfile::tempdir().unwrap();
        let needs_form =
            r#"{"schema_version":1,"error":{"code":"approval-required","message":"confirm"}}"#;
        // From a terminal, Hub first asks with --json; Shield answers that
        // the mode needs its form, then confirms on the terminal and prints
        // one line.
        let issued = fake_shield_with_json(
            dir.path(),
            Some(needs_form),
            "SHIELD_LAUNCH_TOKEN=slt1.a.b\n",
            0,
        );
        assert_eq!(
            token_from(
                &issued,
                "claude",
                "allow-asks",
                dir.path(),
                Some((true, true))
            )
            .unwrap(),
            ("SHIELD_LAUNCH_TOKEN".into(), "slt1.a.b".into())
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("arguments"))
                .unwrap()
                .trim(),
            "session token create --agent claude --mode allow-asks"
        );
        let declined = fake_shield_with_json(dir.path(), Some(needs_form), "", 130);
        assert_eq!(
            token_from(
                &declined,
                "claude",
                "allow-all",
                dir.path(),
                Some((true, true))
            )
            .unwrap_err()
            .code,
            "shield_confirmation_declined"
        );
        // A disabled checkout is reported with Shield's structured reason
        // from a terminal too, before any form.
        let disabled = fake_shield_with_json(
            dir.path(),
            Some(
                r#"{"schema_version":1,"error":{"code":"enforcement-disabled","message":"acme disabled"}}"#,
            ),
            "SHIELD_LAUNCH_TOKEN=slt1.a.b\n",
            0,
        );
        let error = token_from(
            &disabled,
            "claude",
            "allow-asks",
            dir.path(),
            Some((true, true)),
        )
        .unwrap_err();
        assert_eq!(error.code, "shield_enforcement_disabled");
        assert!(error.message.contains("acme disabled"), "{}", error.message);
        // Without a terminal Hub asks with --json and maps Shield's refusals.
        for (shield_code, hub_code) in [
            ("approval-required", "shield_confirmation_required"),
            ("enforcement-disabled", "shield_enforcement_disabled"),
        ] {
            let refused = fake_shield(
                dir.path(),
                &format!(
                    r#"{{"schema_version":1,"error":{{"code":"{shield_code}","message":"acme reason"}}}}"#
                ),
                1,
            );
            let error = token_from(&refused, "claude", "allow-asks", dir.path(), None).unwrap_err();
            assert_eq!(error.code, hub_code);
            assert!(error.message.contains("acme reason"), "{}", error.message);
            assert!(
                std::fs::read_to_string(dir.path().join("arguments"))
                    .unwrap()
                    .trim()
                    .ends_with("--json")
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_allowing_mode_requires_both_cli_terminal_streams() {
        let dir = tempfile::tempdir().unwrap();
        let shield = fake_shield_with_json(
            dir.path(),
            Some(r#"{"error":{"code":"approval-required","message":"confirm"}}"#),
            "SHIELD_LAUNCH_TOKEN=slt1.a.b\n",
            0,
        );
        for streams in [(false, true), (true, false), (false, false)] {
            let error =
                token_from(&shield, "claude", "allow-all", dir.path(), Some(streams)).unwrap_err();
            assert_eq!(error.code, "shield_confirmation_required");
            assert!(
                std::fs::read_to_string(dir.path().join("arguments"))
                    .unwrap()
                    .trim()
                    .ends_with("--json")
            );
        }
    }
}
