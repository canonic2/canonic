//! Deduplicate partial and complete observations of each upstream message.
use super::Error;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
struct Counts {
    prompt: u64,
    read: u64,
    write: u64,
    output: u64,
    thinking: u64,
}

#[derive(Default)]
pub(super) struct Ledger {
    calls: BTreeMap<String, Counts>,
    newest: Option<String>,
}

fn retain(saved: &mut u64, field: &Value) -> Result<(), Error> {
    if !field.is_null() {
        *saved = (*saved).max(field.as_u64().ok_or(Error::Protocol)?);
    }
    Ok(())
}

impl Ledger {
    pub(super) fn update(&mut self, id: &str, usage: &Value) -> Result<(), Error> {
        if !self.calls.contains_key(id) {
            if self.calls.len() >= 4096 {
                return Err(Error::Protocol);
            }
            self.newest = Some(id.to_owned());
        }
        let row = self.calls.entry(id.to_owned()).or_default();
        retain(&mut row.prompt, &usage["input_tokens"])?;
        retain(&mut row.read, &usage["cache_read_input_tokens"])?;
        retain(&mut row.write, &usage["cache_creation_input_tokens"])?;
        retain(&mut row.output, &usage["output_tokens"])?;
        retain(
            &mut row.thinking,
            &usage["output_tokens_details"]["thinking_tokens"],
        )
    }

    pub(super) fn result(&mut self, frame: &Value) -> Result<(), Error> {
        if frame["num_turns"] == 1 && self.calls.len() <= 1 {
            let id = self.newest.clone();
            self.update(id.as_deref().unwrap_or("result"), &frame["usage"])?;
        }
        Ok(())
    }

    pub(super) fn snapshot(&self) -> Result<Value, Error> {
        let mut output = 0u64;
        let mut reasoning = 0u64;
        for counts in self.calls.values() {
            output = output.checked_add(counts.output).ok_or(Error::Protocol)?;
            reasoning = reasoning
                .checked_add(counts.thinking)
                .ok_or(Error::Protocol)?;
        }
        let words = output.checked_sub(reasoning).ok_or(Error::Protocol)?;
        let input = if let Some(row) = self.newest.as_ref().and_then(|id| self.calls.get(id)) {
            let total = row
                .prompt
                .checked_add(row.read)
                .and_then(|v| v.checked_add(row.write))
                .ok_or(Error::Protocol)?;
            json!({"total":total,"noCache":row.prompt,"cacheRead":row.read,"cacheWrite":row.write})
        } else {
            json!({})
        };
        Ok(
            json!({"inputTokens":input,"outputTokens":{"total":output,"reasoning":reasoning,"text":words}}),
        )
    }
}
