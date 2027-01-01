//! Caller-selected session options shared by raw and foreground ACP.
use super::{
    Instructions, Open, Result, Session, Value, bounded, invalid, json, protocol, unsupported,
};
use std::{
    borrow::Cow,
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
    antigravity_eager_mcp: Vec<String>,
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

    /// Name Antigravity ACP servers to initialize eagerly before the first
    /// prompt (`_meta.antigravity.eagerMcpServers`), applied only when the
    /// peer advertises Antigravity `>= 1.5.26`.
    pub fn antigravity_eager_mcp(&mut self, servers: impl IntoIterator<Item = String>) {
        self.antigravity_eager_mcp = servers.into_iter().collect();
    }

    /// # Errors
    /// Rejects invalid session settings or unsupported resume requests.
    pub fn open(&self, caps: &Value, cwd: &Path, resume: Option<&str>) -> Result<Value> {
        self.open_with(caps, None, cwd, resume)
    }

    /// Like [`Self::open`], reading the full `initialize` result so
    /// Antigravity-specific session extensions apply only to peers that
    /// advertise them.
    ///
    /// # Errors
    /// Rejects invalid session settings or unsupported resume requests.
    pub fn open_for_agent(
        &self,
        init_result: &Value,
        cwd: &Path,
        resume: Option<&str>,
    ) -> Result<Value> {
        self.open_with(
            &init_result["agentCapabilities"],
            Some(&init_result["agentInfo"]),
            cwd,
            resume,
        )
    }

    fn select_servers<'a>(
        &'a self,
        caps: &'a Value,
        eager_supported: bool,
    ) -> (Cow<'a, Value>, Cow<'a, [Value]>) {
        // Antigravity v1 may omit `mcpCapabilities.http` even though it
        // supports Streamable HTTP servers. When falling back for another
        // peer, keep only servers whose transport that peer advertised.
        if eager_supported
            && (caps["mcpCapabilities"].is_null() || caps["mcpCapabilities"]["http"].is_null())
        {
            let mut compatible = if caps.is_object() {
                caps.clone()
            } else {
                json!({})
            };
            if !compatible["mcpCapabilities"].is_object() {
                compatible["mcpCapabilities"] = json!({});
            }
            compatible["mcpCapabilities"]["http"] = json!(true);
            return (Cow::Owned(compatible), Cow::Borrowed(&self.servers));
        }
        if !self.antigravity_eager_mcp.is_empty() && !eager_supported {
            let filtered = self
                .servers
                .iter()
                .filter(|server| match server.get("type").and_then(Value::as_str) {
                    None | Some("stdio") => true,
                    Some(kind @ ("http" | "sse")) => caps["mcpCapabilities"][kind] == true,
                    _ => false,
                })
                .cloned()
                .collect();
            return (Cow::Borrowed(caps), Cow::Owned(filtered));
        }
        (Cow::Borrowed(caps), Cow::Borrowed(&self.servers))
    }

    fn open_with(
        &self,
        caps: &Value,
        agent_info: Option<&Value>,
        cwd: &Path,
        resume: Option<&str>,
    ) -> Result<Value> {
        let eager_supported = !self.antigravity_eager_mcp.is_empty()
            && agent_info.is_some_and(super::antigravity::supports_eager_mcp);
        let (effective_caps, servers) = self.select_servers(caps, eager_supported);
        let workspace = Session {
            cwd,
            servers: servers.as_ref(),
            additional_directories: self.additional_directories.as_deref(),
        };
        let mut params = workspace.params(effective_caps.as_ref(), false)?;
        configure(
            &mut params,
            effective_caps.as_ref(),
            false,
            self.prompt.clone(),
            self.settings
                .iter()
                .map(|(key, value)| (key.as_str(), value)),
        )?;
        if eager_supported {
            let mut valid = Vec::new();
            let mut seen = BTreeSet::new();
            for name in &self.antigravity_eager_mcp {
                let id = protocol::id(name)?;
                if !seen.insert(id) {
                    return Err(invalid());
                }
                if !servers
                    .iter()
                    .any(|server| server["name"].as_str() == Some(id))
                {
                    return Err(invalid());
                }
                valid.push(id);
            }
            if !valid.is_empty() {
                params["_meta"] = json!({"antigravity":{"eagerMcpServers":valid}});
            }
        }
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
