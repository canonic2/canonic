//! CLI initialization exchange. No prompt, tool execution or transcript.
use super::ClaudeCode;
use crate::{Error, ModelList};
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    time::timeout,
};

impl ClaudeCode {
    /// Request the model catalog from SDK initialization without a user turn.
    ///
    /// # Errors
    /// Returns an error for a failed, oversized or timed-out exchange.
    pub async fn model_ids(&self) -> Result<Vec<String>, Error> {
        timeout(Duration::from_secs(6), self.initialize_models())
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn initialize_models(&self) -> Result<Vec<String>, Error> {
        let cwd = tempfile::tempdir().map_err(|_| Error::Process)?;
        let mut child = self
            .command(cwd.path())?
            .args([
                "--print",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--tools",
                "",
            ])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|_| Error::Process)?;
        let mut input = child.stdin.take().ok_or(Error::Response)?;
        input.write_all(br#"{"type":"control_request","request_id":"models","request":{"subtype":"initialize","hooks":{}}}
"#).await.map_err(|_| Error::Response)?;
        let output = child.stdout.take().ok_or(Error::Response)?;
        let mut reader = BufReader::new(output).take(ModelList::MAX_BYTES as u64 + 1);
        let mut line = String::new();
        loop {
            line.clear();
            if reader
                .read_line(&mut line)
                .await
                .map_err(|_| Error::Response)?
                == 0
            {
                return Err(Error::Response);
            }
            if reader.limit() == 0 {
                return Err(Error::Limit);
            }
            let msg: Value = serde_json::from_str(&line).map_err(|_| Error::Response)?;
            let reply = &msg["response"];
            if msg["type"] != "control_response" || reply["request_id"] != "models" {
                continue;
            }
            if reply["subtype"] != "success" {
                return Err(Error::Response);
            }
            let rows = reply["response"]["models"]
                .as_array()
                .ok_or(Error::Response)?;
            let ids = rows
                .iter()
                .filter_map(|row| {
                    row["resolvedModel"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| row["value"].as_str())
                })
                .filter(|id| ModelList::valid_id(id))
                .take(ModelList::MAX_IDS)
                .map(str::to_owned)
                .collect();
            drop(input);
            let _ = child.kill().await;
            return Ok(ids);
        }
    }
}
