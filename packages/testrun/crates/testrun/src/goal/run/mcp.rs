//! MCP exchanges of a Markdown goal: requests with run variables, the reply
//! `result` steps read, and the rule that an exchange must succeed unless a
//! `result error` step checks it.

use super::{EVIDENCE_BYTES, Failure, Runner, Step0, checks, excerpt, expand};
use crate::goal::syntax::StepKind;
use crate::program::Kind;
use serde_json::{Value, json};
use std::collections::BTreeMap;

impl Runner<'_> {
    /// Sends one request and keeps its reply for the `result` steps after it.
    /// An error the goal doesn't expect fails here, so no later step hides it.
    pub(super) async fn exchange(
        &mut self,
        line: usize,
        action: Value,
        snapshot: Option<&str>,
    ) -> Step0 {
        let action = expand_json(&action, &self.vars().await);
        // Written before the reply, so the transcript names a request that
        // never got one. It stays plain JSON, a spelling secrets are masked in.
        self.keep_transcript(&format!("> {action}\n"));
        let result = self.act(line, Kind::Mcp, action).await?;
        let reply = reply_text(&result);
        let status = result["errorClass"]
            .as_str()
            .map_or_else(|| "ok".to_owned(), |class| format!("{class} error"));
        // Shortened, so large replies leave room for the rest of the goal.
        let shown = excerpt(&self.shown(&reply), EVIDENCE_BYTES, "");
        self.keep_transcript(&format!("{shown}\n? {status}\n"));
        if result["ok"] != true && (snapshot.is_some() || !self.expects_error(line)) {
            return Err(self.exchange_failure(line, &result));
        }
        self.last_result = Some(result);
        match snapshot {
            Some(name) => self.snapshot(line, name, &reply),
            None => Ok(()),
        }
    }

    /// Answers the server's next elicitation.
    pub(super) async fn answer(&mut self, line: usize, decision: &str, content: &Value) -> Step0 {
        let mut answer = json!({"action":"mcp_answer","decision":decision});
        if !content.is_null() {
            answer["content"] = expand_json(content, &self.vars().await);
        }
        self.act(line, Kind::Mcp, answer).await?;
        Ok(())
    }

    fn exchange_failure(&self, line: usize, result: &Value) -> Box<Failure> {
        let message = format!(
            "{} failed ({}): {}; add `result error {}` after it if that is expected",
            result["method"].as_str().unwrap_or("The request"),
            result["errorClass"].as_str().unwrap_or("unknown"),
            result["error"]["message"].as_str().unwrap_or_default(),
            result["errorClass"].as_str().unwrap_or("CLASS"),
        );
        let mut failure = self.failure(line, message);
        failure.output =
            Some(self.shown(&serde_json::to_string_pretty(result).unwrap_or_default()));
        failure
    }

    /// Whether a `result error` step before the next exchange allows the one
    /// at `line` to fail. `! result error` without a class allows no error.
    fn expects_error(&self, line: usize) -> bool {
        self.goal
            .steps
            .iter()
            .filter(|step| step.line > line)
            .find(|step| {
                matches!(
                    step.kind,
                    StepKind::ResultError(_)
                        | StepKind::McpList { .. }
                        | StepKind::McpCall { .. }
                        | StepKind::McpRequest { .. }
                ) && step
                    .conditions
                    .iter()
                    .all(|c| checks::holds(c, self.project))
            })
            .is_some_and(|step| match &step.kind {
                StepKind::ResultError(class) => !step.negated || class.is_some(),
                _ => false,
            })
    }
}

/// What a server replied: the result, or the error of a failed exchange.
pub(super) fn reply_text(exchange: &Value) -> String {
    let reply = if exchange["ok"] == true {
        &exchange["result"]
    } else {
        &exchange["error"]
    };
    serde_json::to_string_pretty(reply).unwrap_or_default()
}

/// `value` with run variables replaced in every string, as in a step's words.
fn expand_json(value: &Value, vars: &BTreeMap<String, String>) -> Value {
    match value {
        Value::String(text) => expand(text, vars).into(),
        Value::Array(items) => items.iter().map(|item| expand_json(item, vars)).collect(),
        Value::Object(entries) => entries
            .iter()
            .map(|(name, item)| (expand(name, vars), expand_json(item, vars)))
            .collect(),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_variables_in_every_json_string() {
        let vars = BTreeMap::from([("WORK".to_owned(), r"C:\run".to_owned())]);
        assert_eq!(
            expand_json(
                &json!({"${WORK}/a":["${WORK}",{"deep":"at ${WORK}/b ${OTHER}"}],"count":1,"none":null}),
                &vars
            ),
            json!({r"C:\run/a":[r"C:\run",{"deep":r"at C:\run/b ${OTHER}"}],"count":1,"none":null})
        );
    }
}
