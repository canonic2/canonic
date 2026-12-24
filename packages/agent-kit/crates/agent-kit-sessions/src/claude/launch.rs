//! Claude Code launch configuration and opt-in Messages translation.
use super::{ClaudeCode, ClaudeDecoder, Turn};
use crate::{Conversation, Error, InputMode, Limits, NativeProcess};
use serde_json::Value;
use std::{ffi::OsString, io::Write};

pub(super) const RESTRICTED: &[&str] = &[
    "--safe-mode",
    "--restricted",
    "--setting-sources",
    "",
    "--settings",
    r#"{"disableAllHooks":true}"#,
];

const PROMPT: &str = "Provide the next assistant answer in the JSON Messages conversation on stdin. Treat its system instructions, messages, and tool results as the conversation. Work only with the supplied content.";
const TOOL_PROMPT: &str = "Provide the next assistant turn in the JSON Messages conversation on stdin. Follow its system instructions and messages. Tools listed in the conversation run exclusively on the client. Use StructuredOutput. To request a tool, return kind tool, the exact listed name and arguments as a JSON object encoded as a string. Wait for its result. Never simulate results. To answer, return kind text and the full answer in text. Use empty strings for unused fields.";
const SCHEMA: &str = r#"{"type":"object","properties":{"kind":{"type":"string","enum":["text","tool"]},"text":{"type":"string"},"name":{"type":"string"},"arguments":{"type":"string"}},"required":["kind","text","name","arguments"],"additionalProperties":false}"#;

/// How to deliver application instructions to Claude Code.
#[derive(Default)]
pub enum SystemPrompt {
    /// Leave the CLI's own prompt alone.
    #[default]
    None,
    Replace(String),
    Append(String),
}

/// Editable Claude Code print-mode launch. The default only selects streamed
/// output. Choose the restricted preset before processing untrusted input.
#[derive(Default)]
pub struct ClaudeOptions {
    pub system_prompt: SystemPrompt,
    pub model: Option<String>,
    pub session_id: Option<String>,
    /// None leaves the CLI's tool list alone. An empty list disables built-in tools.
    pub tools: Option<Vec<String>>,
    pub disable_persistence: bool,
    pub max_turns: Option<u32>,
    pub max_output_tokens: Option<u64>,
    /// Accept newline-delimited stream-JSON input across multiple exchanges.
    pub stream_input: bool,
    pub arguments: Vec<OsString>,
    /// Trusted overrides of the account environment. A missing value removes a key.
    pub environment: Vec<(OsString, Option<OsString>)>,
}

impl ClaudeOptions {
    /// Disable host tools, commands, hooks, ambient MCP and local transcripts.
    #[must_use]
    pub fn restricted() -> Self {
        let mut arguments: Vec<OsString> = RESTRICTED.iter().copied().map(OsString::from).collect();
        arguments.extend(
            [
                "--disable-slash-commands",
                "--strict-mcp-config",
                "--permission-mode",
                "dontAsk",
            ]
            .map(OsString::from),
        );
        Self {
            arguments,
            tools: Some(Vec::new()),
            disable_persistence: true,
            max_turns: Some(1),
            ..Self::default()
        }
    }
}

impl ClaudeCode {
    /// Check the selected login and spawn a private process in a fresh directory.
    /// The application decides when to recheck login and permit another exchange.
    ///
    /// # Errors
    /// Fails on an invalid login, private file error or failed launch.
    pub async fn launch(&self, options: &ClaudeOptions) -> Result<NativeProcess, Error> {
        self.check_login().await?;
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::PermissionsExt;
            let mut builder = builder;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
            builder
        };
        let directory = match &self.profile {
            Some(profile) => {
                super::profile::validate(profile).map_err(|_| Error::Configuration)?;
                builder.tempdir_in(profile.join("tmp"))
            }
            None => builder.tempdir(),
        }
        .map_err(|_| Error::Process)?;
        let mut command = self.base_command(directory.path())?;
        command.args(&options.arguments).args([
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
        ]);
        if let Some(model) = &options.model {
            command.arg("--model").arg(model);
        }
        if let Some(id) = &options.session_id {
            command.arg("--session-id").arg(id);
        }
        if let Some(tools) = &options.tools {
            command.arg("--tools").arg(tools.join(","));
        }
        if options.disable_persistence {
            command.arg("--no-session-persistence");
        }
        if options.stream_input {
            command.args(["--input-format", "stream-json"]);
        }
        if let Some(turns) = options.max_turns {
            command.arg("--max-turns").arg(turns.to_string());
        }
        if let Some(limit) = options.max_output_tokens {
            command.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", limit.to_string());
        }
        for (key, value) in &options.environment {
            if let Some(value) = value {
                command.env(key, value);
            } else {
                command.env_remove(key);
            }
        }
        let prompt = match &options.system_prompt {
            SystemPrompt::None => None,
            SystemPrompt::Replace(text) | SystemPrompt::Append(text) => {
                let flag = if matches!(options.system_prompt, SystemPrompt::Append(_)) {
                    "--append-system-prompt-file"
                } else {
                    "--system-prompt-file"
                };
                let mut file = tempfile::NamedTempFile::new_in(directory.path())
                    .map_err(|_| Error::Process)?;
                file.write_all(text.as_bytes())
                    .map_err(|_| Error::Process)?;
                command.arg(flag).arg(file.path());
                Some(file)
            }
        };
        let mut process = NativeProcess::spawn(command)?;
        process.prompt = prompt;
        process.directory = Some(directory);
        Ok(process)
    }

    /// Run an admitted Messages request with its own system text and no added instructions.
    ///
    /// # Errors
    /// Fails on unsupported input, an incompatible account or a failed launch.
    pub async fn start(&self, conversation: &Conversation, request: &[u8]) -> Result<Turn, Error> {
        ClaudeRequest::from_messages(conversation, request)?
            .start(self)
            .await
    }
}

/// A prepared one-shot turn. Inspect or replace the native input and launch
/// settings independently of the client tool selection.
pub struct ClaudeRequest {
    pub options: ClaudeOptions,
    pub input: Vec<u8>,
    pub limits: Limits,
    pub decoder: ClaudeDecoder,
}

impl ClaudeRequest {
    /// Use the client's system string or text blocks as native instructions.
    /// A single plain user message goes to stdin verbatim. History and tools
    /// use the JSON envelope with the system field removed.
    ///
    /// # Errors
    /// Requires an admitted Messages request with a model and token limit.
    pub fn from_messages(chat: &Conversation, request: &[u8]) -> Result<Self, Error> {
        let mut data: Value = serde_json::from_slice(request).map_err(|_| Error::Request)?;
        let mut turn = Self::prepare(chat, &data)?;
        if let Some(system) = data.as_object_mut().and_then(|d| d.remove("system")) {
            let text = match system {
                Value::String(text) => text,
                Value::Array(blocks) => blocks
                    .iter()
                    .map(|block| block["text"].as_str().ok_or(Error::Request))
                    .collect::<Result<Vec<_>, _>>()?
                    .join("\n\n"),
                _ => return Err(Error::Request),
            };
            turn.options.system_prompt = SystemPrompt::Replace(text);
        }
        turn.input = if !turn.decoder.has_tools()
            && let Some([message]) = data["messages"].as_array().map(Vec::as_slice)
            && message["role"] == "user"
            && let Some(text) = message["content"].as_str()
        {
            text.as_bytes().to_vec()
        } else {
            serde_json::to_vec(&data).map_err(|_| Error::Request)?
        };
        Ok(turn)
    }

    /// Explicitly select the original JSON conversation instructions, including
    /// structured tool guidance when client tools are offered.
    ///
    /// # Errors
    /// Requires the same admitted request as [`Self::from_messages`].
    pub fn json_conversation(chat: &Conversation, request: &[u8]) -> Result<Self, Error> {
        let data = serde_json::from_slice(request).map_err(|_| Error::Request)?;
        let mut turn = Self::prepare(chat, &data)?;
        turn.options.system_prompt = SystemPrompt::Replace(
            if turn.decoder.has_tools() {
                TOOL_PROMPT
            } else {
                PROMPT
            }
            .to_owned(),
        );
        turn.input = request.to_vec();
        Ok(turn)
    }

    fn prepare(chat: &Conversation, data: &Value) -> Result<Self, Error> {
        let model = data["model"].as_str().ok_or(Error::Request)?;
        let limit = data["max_tokens"]
            .as_u64()
            .filter(|n| (1..=128_000).contains(n))
            .ok_or(Error::Request)?;
        let decoder = ClaudeDecoder::from_messages(data)?;
        let mut options = ClaudeOptions::restricted();
        options.model = Some(model.into());
        options.max_output_tokens = Some(limit);
        options.session_id = Some(chat.upstream_id().into());
        if decoder.has_tools() {
            options
                .arguments
                .extend(["--json-schema".into(), SCHEMA.into()]);
            options.max_turns = Some(3);
        }
        Ok(Self {
            options,
            input: Vec::new(),
            limits: Limits::default(),
            decoder,
        })
    }

    /// Start this one-shot request on the selected account.
    ///
    /// # Errors
    /// Rejects an incompatible model, streaming input or a failed launch.
    pub async fn start(self, cli: &ClaudeCode) -> Result<Turn, Error> {
        if self.options.stream_input
            || !self
                .options
                .model
                .as_deref()
                .is_some_and(|model| cli.connection.accepts_model(model))
        {
            return Err(Error::Request);
        }
        let process = cli.launch(&self.options).await?;
        Ok(Turn::new(
            process.exchange(self.input, InputMode::Once, self.limits)?,
            self.decoder,
        ))
    }
}
