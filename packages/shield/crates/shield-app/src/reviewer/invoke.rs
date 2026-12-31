//! Single-turn, no-tools subprocess execution of a local coding agent CLI.
use super::{RECURSION_ENV, prompt::VERDICT_SCHEMA};
use crate::configuration::settings::Reviewer;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_STDOUT_BYTES: u64 = 256 * 1024;
const MAX_STDERR_BYTES: u64 = 16 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(25);

struct Launch {
    command: Command,
    stdin_payload: String,
    output_file: Option<PathBuf>,
}

/// Run the configured local reviewer CLI in an isolated empty directory with
/// tools disabled and a strict wall-clock timeout.
pub(crate) fn run(
    reviewer: &Reviewer,
    executable: &Path,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<String, String> {
    let workdir = private_tempdir().map_err(|_| "could not prepare reviewer temp directory")?;
    let Launch {
        mut command,
        stdin_payload,
        output_file,
    } = build_command(
        reviewer,
        executable,
        workdir.path(),
        system_prompt,
        user_prompt,
    )?;
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to launch reviewer `{}`: {error}", reviewer.agent))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let writer = thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(stdin_payload.as_bytes());
        }
    });
    let out_reader = thread::spawn(move || read_bounded(stdout, MAX_STDOUT_BYTES));
    let err_reader = thread::spawn(move || read_bounded(stderr, MAX_STDERR_BYTES));

    let deadline = Instant::now() + Duration::from_secs(reviewer.timeout());
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = writer.join();
                    let _ = out_reader.join();
                    let _ = err_reader.join();
                    return Err(format!(
                        "reviewer `{}` timed out after {}s",
                        reviewer.agent,
                        reviewer.timeout()
                    ));
                }
                thread::sleep(POLL_INTERVAL);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "failed waiting for reviewer `{}`: {error}",
                    reviewer.agent
                ));
            }
        }
    };
    let _ = writer.join();
    let stdout_bytes = out_reader.join().unwrap_or_default();
    let _stderr_bytes = err_reader.join().unwrap_or_default();
    if !status.success() {
        let code = status
            .code()
            .map_or_else(|| "signal".into(), |c| c.to_string());
        return Err(format!(
            "reviewer `{}` exited with status {code}",
            reviewer.agent
        ));
    }
    if let Some(path) = output_file
        && let Ok(file) = fs::File::open(&path)
    {
        let bytes = read_bounded(Some(file), MAX_STDOUT_BYTES);
        if let Ok(text) = String::from_utf8(bytes)
            && !text.trim().is_empty()
        {
            return Ok(text);
        }
    }
    String::from_utf8(stdout_bytes)
        .map_err(|_| format!("reviewer `{}` output was not valid UTF-8", reviewer.agent))
}

fn build_command(
    reviewer: &Reviewer,
    executable: &Path,
    workdir: &Path,
    system_prompt: &str,
    user_prompt: &str,
) -> Result<Launch, String> {
    let mut command = Command::new(executable);
    command
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env(RECURSION_ENV, "1");
    let mut output_file = None;
    let stdin_payload = match reviewer.agent.as_str() {
        "claude" => {
            let prompt_path = workdir.join("system-prompt.txt");
            fs::write(&prompt_path, system_prompt)
                .map_err(|_| "could not write reviewer system prompt")?;
            command
                .args([
                    "-p",
                    "--safe-mode",
                    "--restricted",
                    "--setting-sources",
                    "",
                    "--settings",
                    r#"{"disableAllHooks":true}"#,
                    "--disable-slash-commands",
                    "--strict-mcp-config",
                    "--permission-mode",
                    "dontAsk",
                    "--tools",
                    "",
                    "--no-session-persistence",
                    "--max-turns",
                    "1",
                    "--output-format",
                    "json",
                    "--json-schema",
                    VERDICT_SCHEMA,
                    "--system-prompt-file",
                ])
                .arg(&prompt_path)
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
                .env("CLAUDE_CODE_MAX_RETRIES", "0")
                .env("CLAUDE_CODE_ENABLE_TELEMETRY", "0");
            if let Some(model) = &reviewer.model {
                command.arg("--model").arg(model);
            }
            user_prompt.to_owned()
        }
        "codex" => {
            let schema_path = workdir.join("verdict-schema.json");
            let message_path = workdir.join("last-message.txt");
            fs::write(&schema_path, VERDICT_SCHEMA)
                .map_err(|_| "could not write reviewer output schema")?;
            command
                .args([
                    "exec",
                    "--ephemeral",
                    "--skip-git-repo-check",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--sandbox",
                    "read-only",
                    "--web-search",
                    "disabled",
                    "--no-read-memories",
                    "--no-subagents",
                    "--color",
                    "never",
                    "--output-schema",
                ])
                .arg(&schema_path)
                .arg("--output-last-message")
                .arg(&message_path)
                .arg("-C")
                .arg(workdir);
            if let Some(model) = &reviewer.model {
                command.arg("--model").arg(model);
            }
            command.arg("-");
            output_file = Some(message_path);
            format!("{system_prompt}\n\n{user_prompt}")
        }
        "gemini" => {
            command.args(["-p", "", "-o", "json", "--approval-mode", "plan"]);
            if let Some(model) = &reviewer.model {
                command.arg("--model").arg(model);
            }
            format!("{system_prompt}\n\n{user_prompt}")
        }
        other => return Err(format!("unsupported reviewer agent `{other}`")),
    };
    Ok(Launch {
        command,
        stdin_payload,
        output_file,
    })
}

fn read_bounded<R: Read>(reader: Option<R>, limit: u64) -> Vec<u8> {
    let Some(reader) = reader else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    let _ = reader.take(limit).read_to_end(&mut bytes);
    bytes
}

fn private_tempdir() -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.prefix("shield-review-").tempdir()
}
