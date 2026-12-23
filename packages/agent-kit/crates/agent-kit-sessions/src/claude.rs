//! Run one turn through the unmodified Claude Code CLI, with client-held history.
use super::{Connection, Error};
mod discovery;
mod profile;
pub use profile::{PendingProfile, ProfileError};
#[cfg(test)]
mod tests;
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout},
    task::JoinSet,
    time::{Instant, timeout, timeout_at},
};

const MAX_OUTPUT: u64 = 16 * 1024 * 1024;
const MAX_LINE: u64 = 4 * 1024 * 1024;
const PROMPT: &str = "Provide the next assistant answer in the JSON Messages conversation on stdin. Treat its system instructions, messages, and tool results as the conversation. Work only with the supplied content.";
const TOOL_PROMPT: &str = "Provide the next assistant turn in the JSON Messages conversation on stdin. Follow its system instructions and messages. Tools listed in the conversation run exclusively on the client. Use StructuredOutput. To request a tool, return kind tool, the exact listed name and arguments as a JSON object encoded as a string. Wait for its result. Never simulate results. To answer, return kind text and the full answer in text. Use empty strings for unused fields.";
const SCHEMA: &str = r#"{"type":"object","properties":{"kind":{"type":"string","enum":["text","tool"]},"text":{"type":"string"},"name":{"type":"string"},"arguments":{"type":"string"}},"required":["kind","text","name","arguments"],"additionalProperties":false}"#;

/// Independent upstream identity, never constructed from a caller's identifier.
/// Keep it scoped to one account and conversation.
#[derive(Clone)]
pub struct Conversation(String);

impl Conversation {
    /// Generate a fresh RFC 4122 version 4 session identifier.
    ///
    /// # Errors
    /// Returns an error if the OS random source fails.
    pub fn new() -> Result<Self, Error> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| Error::Process)?;
        bytes[6] = (bytes[6] & 15) | 64;
        bytes[8] = (bytes[8] & 63) | 128;
        let id = format!("{:032x}", u128::from_be_bytes(bytes));
        Ok(Self(format!(
            "{}-{}-{}-{}-{}",
            &id[..8],
            &id[8..12],
            &id[12..16],
            &id[16..20],
            &id[20..]
        )))
    }
}

/// Server-owned executable and account. The CLI owns sign-in and refresh.
pub struct ClaudeCode {
    executable: PathBuf,
    connection: Connection,
    profile: Option<PathBuf>,
    vars: Vec<(&'static str, OsString)>,
    account: Mutex<Option<(String, String)>>,
}

impl ClaudeCode {
    /// Capture just the selected account's environment. Supply a trusted absolute path.
    ///
    /// # Errors
    /// Returns a configuration error for HTTP connections or missing cloud settings.
    pub fn new(connection: Connection, executable: &Path) -> Result<Self, Error> {
        if !executable.is_absolute() || !executable.is_file() {
            return Err(Error::Configuration);
        }
        Self::from_environment(connection, executable, |key| env::var_os(key))
    }

    fn from_environment(
        connection: Connection,
        executable: &Path,
        read: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, Error> {
        let (flag, required, optional): (_, &[&str], &[&str]) = match connection {
            Connection::Claude => (None, &[], &["CLAUDE_CONFIG_DIR"]),
            Connection::Bedrock => (
                Some("CLAUDE_CODE_USE_BEDROCK"),
                &[],
                &[
                    "AWS_REGION",
                    "AWS_DEFAULT_REGION",
                    "AWS_PROFILE",
                    "AWS_ACCESS_KEY_ID",
                    "AWS_SECRET_ACCESS_KEY",
                    "AWS_SESSION_TOKEN",
                    "AWS_BEARER_TOKEN_BEDROCK",
                    "AWS_CONFIG_FILE",
                    "AWS_SHARED_CREDENTIALS_FILE",
                ],
            ),
            Connection::Vertex => (
                Some("CLAUDE_CODE_USE_VERTEX"),
                &["ANTHROPIC_VERTEX_PROJECT_ID", "CLOUD_ML_REGION"],
                &["GOOGLE_APPLICATION_CREDENTIALS", "GOOGLE_CLOUD_PROJECT"],
            ),
            Connection::Foundry => (
                Some("CLAUDE_CODE_USE_FOUNDRY"),
                &["ANTHROPIC_FOUNDRY_RESOURCE"],
                &[
                    "ANTHROPIC_FOUNDRY_API_KEY",
                    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
                    "AZURE_CLIENT_ID",
                    "AZURE_TENANT_ID",
                    "AZURE_CLIENT_SECRET",
                    "AZURE_CONFIG_DIR",
                ],
            ),
            _ => return Err(Error::Configuration),
        };
        let mut vars = vec![];
        if let Some(flag) = flag {
            vars.push((flag, "1".into()));
        }
        for &name in required {
            let value = read(name)
                .filter(|v| !v.is_empty())
                .ok_or(Error::Configuration)?;
            if !value
                .as_encoded_bytes()
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(b))
            {
                return Err(Error::Configuration);
            }
            vars.push((name, value));
        }
        for &name in [
            "HOME",
            "PATH",
            "USER",
            "TMPDIR",
            "SystemRoot",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
        ]
        .iter()
        .chain(optional)
        {
            if let Some(v) = read(name) {
                vars.push((name, v));
            }
        }
        Ok(Self {
            executable: executable.into(),
            connection,
            vars,
            profile: None,
            account: Mutex::new(None),
        })
    }

    fn base_command(&self, dir: &Path) -> Result<tokio::process::Command, Error> {
        let mut cmd = if let Some(profile) = &self.profile {
            profile::validate(profile).map_err(|_| Error::Configuration)?;
            // Set the mask only in the child. No path is interpolated as shell code.
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", r#"umask 077 && exec "$@""#, "claude"])
                .arg(&self.executable);
            command
        } else {
            Command::new(&self.executable)
        };
        cmd.current_dir(dir)
            .env_clear()
            .envs(self.vars.iter().map(|(k, v)| (*k, v)))
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .env("CLAUDE_CODE_MAX_RETRIES", "0")
            .env("CLAUDE_CODE_ENABLE_TELEMETRY", "0")
            .env("OTEL_LOGS_EXPORTER", "none")
            .env("OTEL_METRICS_EXPORTER", "none")
            .env("OTEL_TRACES_EXPORTER", "none")
            .env("OTEL_LOG_RAW_API_BODIES", "");
        let mut cmd = tokio::process::Command::from(cmd);
        cmd.kill_on_drop(true);
        Ok(cmd)
    }
    fn command(&self, dir: &Path) -> Result<tokio::process::Command, Error> {
        let mut cmd = self.base_command(dir)?;
        cmd.args([
            "--safe-mode",
            "--restricted",
            "--setting-sources",
            "",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        Ok(cmd)
    }

    /// Ask the CLI for the active login type without reading account secrets.
    /// Cloud authentication happens on the first call.
    ///
    /// # Errors
    /// Rejects a missing login or a non-subscription identity on the Claude route.
    pub async fn check_login(&self) -> Result<(), Error> {
        if self.connection != Connection::Claude {
            return Ok(());
        }
        let dir = tempfile::tempdir().map_err(|_| Error::Process)?;
        let mut child = self
            .command(self.profile.as_deref().unwrap_or(dir.path()))?
            .args(["auth", "status", "--json"])
            .spawn()
            .map_err(|_| Error::Process)?;
        let mut buf = vec![];
        timeout(Duration::from_secs(15), async {
            child
                .stdout
                .take()
                .ok_or(Error::Process)?
                .take(65537)
                .read_to_end(&mut buf)
                .await
                .map_err(|_| Error::Process)?;
            if buf.len() > 65536 || !child.wait().await.map_err(|_| Error::Process)?.success() {
                return Err(Error::Login);
            }
            let info: Value = serde_json::from_slice(&buf).map_err(|_| Error::Login)?;
            if info["loggedIn"] != true
                || info["authMethod"] != "claude.ai"
                || info["apiProvider"] != "firstParty"
                || !info["subscriptionType"].is_string()
            {
                return Err(Error::Login);
            }
            // Bind this runner to its first validated infrastructure login.
            // Never continue a conversation after an operator switches account.
            // Identity stays in memory and is never included in errors/events.
            let email = info["email"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Error::Login)?;
            let organization = info["orgId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(Error::Login)?;
            let identity = (email.to_owned(), organization.to_owned());
            let mut account = self.account.lock().map_err(|_| Error::Login)?;
            if account.as_ref().is_some_and(|bound| bound != &identity) {
                return Err(Error::Login);
            }
            *account = Some(identity);
            Ok(())
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    /// Start an isolated turn from an already admitted Messages request.
    /// Dropping the turn cancels the child. A request carries its own history.
    ///
    /// # Errors
    /// Returns an error on unsupported input, wrong account or spawn failure.
    pub async fn start(&self, conversation: &Conversation, request: &[u8]) -> Result<Turn, Error> {
        let data: Value = serde_json::from_slice(request).map_err(|_| Error::Request)?;
        let model = data["model"]
            .as_str()
            .filter(|m| self.connection.accepts_model(m))
            .ok_or(Error::Request)?;
        let limit = data["max_tokens"]
            .as_u64()
            .filter(|n| (1..=128_000).contains(n))
            .ok_or(Error::Request)?;
        let tools = Tools::parse(&data)?;
        self.check_login().await?;
        let dir = tempfile::tempdir().map_err(|_| Error::Process)?;
        let mut cmd = self.command(dir.path())?;
        cmd.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", limit.to_string())
            .args([
                "-p",
                "--session-id",
                &conversation.0,
                "--model",
                model,
                "--disable-slash-commands",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--permission-mode",
                "dontAsk",
                "--tools",
                "",
                "--verbose",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
            ]);
        if tools.names.is_empty() {
            cmd.args(["--system-prompt", PROMPT, "--max-turns", "1"]);
        } else {
            cmd.args([
                "--system-prompt",
                TOOL_PROMPT,
                "--json-schema",
                SCHEMA,
                "--max-turns",
                "3",
            ]);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|_| Error::Process)?;
        let mut stdin = child.stdin.take().ok_or(Error::Process)?;
        let stdout = BufReader::new(child.stdout.take().ok_or(Error::Process)?);
        let mut writer = JoinSet::new();
        let input = request.to_vec();
        writer.spawn(async move { stdin.write_all(&input).await });
        Ok(Turn {
            child,
            stdout,
            writer,
            tools,
            remaining: MAX_OUTPUT,
            deadline: Instant::now() + Duration::from_secs(540),
            streamed: false,
            finished: false,
            _dir: dir,
        })
    }
}

struct Tools {
    names: Vec<String>,
    required: bool,
}

impl Tools {
    fn parse(data: &Value) -> Result<Self, Error> {
        let choice = &data["tool_choice"];
        let kind = choice["type"].as_str().unwrap_or("auto");
        if !matches!(kind, "auto" | "any" | "tool" | "none") {
            return Err(Error::Request);
        }
        let mut names = Vec::new();
        if kind != "none" {
            for tool in data["tools"].as_array().into_iter().flatten() {
                let name = tool["name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or(Error::Request)?;
                if kind != "tool" || choice["name"] == name {
                    names.push(name.to_owned());
                }
            }
        }
        let required = matches!(kind, "any" | "tool");
        if required && names.is_empty() {
            return Err(Error::Request);
        }
        Ok(Self { names, required })
    }

    fn result(&self, record: &Value, streamed: bool) -> Result<Event, Error> {
        if record["is_error"] != false || record["subtype"] != "success" {
            return Err(Error::Response);
        }
        let usage = &record["usage"];
        let counts = serde_json::json!({
            "input_tokens":usage["input_tokens"].as_u64(),
            "output_tokens":usage["output_tokens"].as_u64(),
            "cache_read_input_tokens":usage["cache_read_input_tokens"].as_u64(),
            "cache_creation_input_tokens":usage["cache_creation_input_tokens"].as_u64(),
        });
        let value = &record["structured_output"];
        let block = if self.names.is_empty() {
            let text = record["result"].as_str().ok_or(Error::Response)?;
            if streamed {
                None
            } else {
                Some(serde_json::json!({"type":"text","text":text}))
            }
        } else if value["kind"] == "text" && !self.required {
            let text = value["text"].as_str().ok_or(Error::Response)?;
            Some(serde_json::json!({"type":"text","text":text}))
        } else if value["kind"] == "tool" && self.names.iter().any(|name| value["name"] == *name) {
            let input: Value =
                serde_json::from_str(value["arguments"].as_str().ok_or(Error::Response)?)
                    .map_err(|_| Error::Response)?;
            if !input.is_object() {
                return Err(Error::Response);
            }
            Some(serde_json::json!({"type":"tool_use","name":value["name"],"input":input}))
        } else {
            return Err(Error::Response);
        };
        Ok(Event::Done {
            block,
            usage: counts,
        })
    }
}

/// The consumer assigns its own message and tool identifiers.
#[derive(Debug)]
pub enum Event {
    /// A plain text delta. Tool decisions are buffered until validated.
    Text(String),
    /// Final content when no deltas were emitted, plus observed token counts.
    Done { block: Option<Value>, usage: Value },
}

/// Owns the CLI, private working directory and bounded request writer.
pub struct Turn {
    child: Child,
    stdout: BufReader<ChildStdout>,
    writer: JoinSet<std::io::Result<()>>,
    tools: Tools,
    remaining: u64,
    deadline: Instant,
    streamed: bool,
    finished: bool,
    _dir: tempfile::TempDir,
}

impl Turn {
    /// Receive one delta or a terminal result. Stop polling after completion.
    ///
    /// # Errors
    /// A failed exit, invalid result, size limit or expired deadline ends the turn.
    pub async fn next_event(&mut self) -> Result<Event, Error> {
        if self.finished {
            return Err(Error::Response);
        }
        self.finished = true;
        let result = timeout_at(self.deadline, self.read())
            .await
            .map_err(|_| Error::Timeout)?;
        if matches!(result, Ok(Event::Text(_))) {
            self.finished = false;
        }
        result
    }

    async fn read(&mut self) -> Result<Event, Error> {
        let mut line = Vec::new();
        loop {
            line.clear();
            let limit = self.remaining.min(MAX_LINE);
            let len = (&mut self.stdout)
                .take(limit + 1)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|_| Error::Process)? as u64;
            if len == 0 {
                return Err(Error::Response);
            }
            if len > limit {
                return Err(Error::Limit);
            }
            self.remaining -= len;
            let record: Value = serde_json::from_slice(&line).map_err(|_| Error::Response)?;
            if !record["parent_tool_use_id"].is_null() {
                continue;
            }
            if record["type"] == "result" {
                let event = self.tools.result(&record, self.streamed)?;
                if !matches!(self.writer.join_next().await, Some(Ok(Ok(())))) {
                    return Err(Error::Process);
                }
                let tail = tokio::io::copy(
                    &mut (&mut self.stdout).take(self.remaining + 1),
                    &mut tokio::io::sink(),
                )
                .await
                .map_err(|_| Error::Process)?;
                if tail > self.remaining {
                    return Err(Error::Limit);
                }
                if !self
                    .child
                    .wait()
                    .await
                    .map_err(|_| Error::Process)?
                    .success()
                {
                    return Err(Error::Response);
                }
                return Ok(event);
            }
            let delta = &record["event"]["delta"];
            if self.tools.names.is_empty()
                && record["type"] == "stream_event"
                && delta["type"] == "text_delta"
            {
                let text = delta["text"].as_str().ok_or(Error::Response)?;
                self.streamed = true;
                return Ok(Event::Text(text.to_owned()));
            }
        }
    }
}
