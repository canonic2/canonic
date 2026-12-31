//! Caller-selected session options shared by raw and foreground ACP.
use super::{
    Instructions, Open, Result, Session, Value, bounded, invalid, json, protocol, unsupported,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Foreground v1 options. Start with `Setup::default()` and set only
/// reviewed fields. Treat the contents as private, including server URLs.
#[derive(Clone, Default)]
pub struct Setup {
    pub servers: Vec<Value>,
    pub additional_directories: Option<Vec<PathBuf>>,
    pub settings: Vec<(String, Value)>,
    prompt: Option<Value>,
}

fn prompt(input: Instructions<'_>) -> Value {
    let (mode, text) = match input {
        Instructions::Append(text) => ("append", text),
        Instructions::Override(text) => ("override", text),
    };
    json!({"mode":mode,"content":[{"type":"text","text":text}]})
}

impl Setup {
    /// Set or clear the native system prompt. Never prepend to user content.
    pub fn instructions(&mut self, input: Option<Instructions<'_>>) {
        self.prompt = input.map(prompt);
    }

    /// # Errors
    /// Rejects invalid session settings or unsupported resume requests.
    pub fn open(&self, caps: &Value, cwd: &Path, resume: Option<&str>) -> Result<Value> {
        let workspace = Session {
            cwd,
            servers: &self.servers,
            additional_directories: self.additional_directories.as_deref(),
        };
        let mut params = workspace.params(caps, false)?;
        configure(
            &mut params,
            caps,
            false,
            self.prompt.clone(),
            self.settings
                .iter()
                .map(|(key, value)| (key.as_str(), value)),
        )?;
        let method = if let Some(session) = resume {
            params["sessionId"] = json!(protocol::id(session)?);
            "session/load"
        } else {
            "session/new"
        };
        let mut frame = json!({"jsonrpc":"2.0","id":2,"method":method});
        frame["params"] = params;
        bounded(&frame)?;
        Ok(frame)
    }
}

pub(super) fn configure_open(
    params: &mut Value,
    caps: &Value,
    v2: bool,
    session: Open<'_>,
    instructions: Option<Instructions<'_>>,
    settings: &[(&str, Value)],
) -> Result<()> {
    if matches!(session, Open::Fork(_)) && (instructions.is_some() || !settings.is_empty()) {
        return Err(unsupported());
    }
    configure(
        params,
        caps,
        v2,
        instructions.map(prompt),
        settings.iter().map(|(k, v)| (*k, v)),
    )
}

fn configure<'a>(
    params: &mut Value,
    caps: &Value,
    v2: bool,
    instructions: Option<Value>,
    settings: impl ExactSizeIterator<Item = (&'a str, &'a Value)>,
) -> Result<()> {
    let group = if v2 { "session" } else { "sessionCapabilities" };
    if settings.len() != 0 {
        let options = &caps[group]["options"];
        if !(options.is_object() || (!v2 && options == true)) {
            return Err(unsupported());
        }
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        for (key, value) in settings {
            if !seen.insert(key) || !(value.is_string() || value.is_boolean()) {
                return Err(invalid());
            }
            entries.push(setting(key, value.clone(), v2)?);
        }
        params["configOptions"] = Value::Array(entries);
    }
    if let Some(instructions) = instructions {
        let cap = &caps[group]["systemPrompt"];
        if !cap.is_object()
            || (instructions["mode"] == "override" && !cap["mode"]["override"].is_object())
        {
            return Err(unsupported());
        }
        params["systemPrompt"] = instructions;
    }
    Ok(())
}

pub(super) fn setting(key: &str, value: Value, v2: bool) -> Result<Value> {
    let mut entry = json!({"configId":protocol::id(key)?});
    match &value {
        Value::Bool(_) => entry["type"] = json!("boolean"),
        Value::String(_) if v2 => entry["type"] = json!("id"),
        _ if v2 => return Err(invalid()),
        _ => {}
    }
    entry["value"] = value;
    Ok(entry)
}
