//! Launch an isolated Claude Code turn and validate its streamed events and tool requests.
use super::ClaudeCode;
use crate::{Conversation, Error};
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout},
    task::JoinSet,
    time::{Instant, timeout_at},
};

const MAX_OUTPUT: u64 = 16 * 1024 * 1024;
const MAX_LINE: u64 = 4 * 1024 * 1024;
const PROMPT: &str = "Provide the next assistant answer in the JSON Messages conversation on stdin. Treat its system instructions, messages, and tool results as the conversation. Work only with the supplied content.";
const TOOL_PROMPT: &str = "Provide the next assistant turn in the JSON Messages conversation on stdin. Follow its system instructions and messages. Tools listed in the conversation run exclusively on the client. Use StructuredOutput. To request a tool, return kind tool, the exact listed name and arguments as a JSON object encoded as a string. Wait for its result. Never simulate results. To answer, return kind text and the full answer in text. Use empty strings for unused fields.";
const SCHEMA: &str = r#"{"type":"object","properties":{"kind":{"type":"string","enum":["text","tool"]},"text":{"type":"string"},"name":{"type":"string"},"arguments":{"type":"string"}},"required":["kind","text","name","arguments"],"additionalProperties":false}"#;

impl ClaudeCode {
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
                conversation.upstream_id(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_client_tools_and_validated_results_leave_the_turn() {
        let tools=Tools::parse(&json!({"tools":[{"name":"read"},{"name":"write"}],"tool_choice":{"type":"tool","name":"read"}})).unwrap();
        let mut record = json!({"type":"result","subtype":"success","is_error":false,"session_id":"local","usage":{"input_tokens":4,"private":"value"},"structured_output":{"kind":"tool","name":"read","arguments":"{\"file\":\"a\"}"}});
        let Event::Done {
            block: Some(block),
            usage,
        } = tools.result(&record, false).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            block,
            json!({"type":"tool_use","name":"read","input":{"file":"a"}})
        );
        assert_eq!(usage["input_tokens"], 4);
        assert!(usage.get("private").is_none());
        record["structured_output"]["name"] = "write".into();
        assert!(tools.result(&record, false).is_err());
        record["structured_output"]["name"] = "read".into();
        record["structured_output"]["arguments"] = "[]".into();
        assert!(tools.result(&record, false).is_err());
        record["structured_output"] = json!({"kind":"text","text":"answer"});
        assert!(tools.result(&record, false).is_err());
        record["is_error"] = true.into();
        assert!(
            Tools::parse(&json!({}))
                .unwrap()
                .result(&record, false)
                .is_err()
        );
    }
}
