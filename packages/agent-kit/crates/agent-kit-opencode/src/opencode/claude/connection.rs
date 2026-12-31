//! Prepare private Claude Code connection overrides from a host-reviewed
//! provider. Resolve paths against explicit roots, never ambient state.
use super::Invalid;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

/// Keep this value out of logs. No credentials are read or published.
pub struct Connection {
    pub directories: Vec<PathBuf>,
    pub environment: BTreeMap<String, String>,
}

fn directories(config: &Value, cwd: &Path, home: &Path) -> Result<Vec<PathBuf>, Invalid> {
    if !cwd.is_absolute() || !home.is_absolute() {
        return Err(Invalid);
    }
    let items = match config {
        Value::Null => return Ok(Vec::new()),
        Value::String(_) => std::slice::from_ref(config),
        Value::Array(items) => items.as_slice(),
        _ => return Err(Invalid),
    };
    let mut dirs = Vec::new();
    for item in items {
        let name = item
            .as_str()
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .ok_or(Invalid)?;
        let path = if let Some(relative) = name.strip_prefix("~/") {
            home.join(relative.trim_start_matches('/'))
        } else {
            cwd.join(name)
        };
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    normalized.pop();
                }
                _ => normalized.push(component),
            }
        }
        if !normalized.is_absolute() {
            return Err(Invalid);
        }
        dirs.push(normalized);
    }
    Ok(dirs)
}

fn custom_headers(headers: &Value) -> Result<Vec<String>, Invalid> {
    if headers.is_null() {
        return Ok(Vec::new());
    }
    let mut lines = Vec::new();
    let mut names = BTreeSet::new();
    for (name, value) in headers.as_object().ok_or(Invalid)? {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err(Invalid);
        }
        let data = value
            .as_str()
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or(Invalid)?;
        lines.push(format!("{name}: {data}"));
    }
    Ok(lines)
}

impl Connection {
    /// Map provider settings, headers and body into private overrides.
    /// Keep all configured profiles available for explicit selection.
    /// The application must approve endpoints, directories, headers and
    /// credential destinations before using any of these values.
    ///
    /// # Errors
    /// Rejects malformed settings, ambiguous headers and invalid paths.
    pub fn read(provider: &Value, cwd: &Path, home: &Path) -> Result<Self, Invalid> {
        let settings = &provider["settings"];
        if !provider.is_object() || (!settings.is_null() && !settings.is_object()) {
            return Err(Invalid);
        }
        let directories = directories(&settings["configDir"], cwd, home)?;
        let mut env = BTreeMap::new();
        for (name, key) in [
            ("baseURL", "ANTHROPIC_BASE_URL"),
            ("apiKey", "ANTHROPIC_API_KEY"),
            ("authToken", "ANTHROPIC_AUTH_TOKEN"),
        ] {
            if let Some(v) = settings.get(name) {
                let text = v
                    .as_str()
                    .filter(|s| !s.chars().any(char::is_control))
                    .ok_or(Invalid)?;
                env.insert(key.to_owned(), text.to_owned());
            }
        }
        for (name, key) in [
            ("headerTimeout", "API_TIMEOUT_MS"),
            ("chunkTimeout", "CLAUDE_STREAM_IDLE_TIMEOUT_MS"),
        ] {
            if let Some(v) = settings.get(name) {
                env.insert(key.to_owned(), v.as_u64().ok_or(Invalid)?.to_string());
            }
        }
        if let Some(first) = directories.first() {
            env.insert(
                "CLAUDE_CONFIG_DIR".into(),
                first.to_str().ok_or(Invalid)?.to_owned(),
            );
        }
        let headers = custom_headers(&provider["headers"])?;
        if !headers.is_empty() {
            env.insert("ANTHROPIC_CUSTOM_HEADERS".into(), headers.join("\n"));
        }
        if let Some(body) = provider.get("body")
            && !body.as_object().ok_or(Invalid)?.is_empty()
        {
            env.insert("CLAUDE_CODE_EXTRA_BODY".into(), body.to_string());
        }
        Ok(Self {
            directories,
            environment: env,
        })
    }

    /// Select a configured profile. Pass whether the parent explicitly
    /// overrides the default directory. The default home profile can
    /// otherwise retain normal Claude credential lookup.
    ///
    /// # Errors
    /// Rejects an unavailable index or malformed home directory.
    pub fn select(&mut self, index: usize, home: &Path, inherited: bool) -> Result<(), Invalid> {
        let profile = self.directories.get(index).ok_or(Invalid)?;
        if !home.is_absolute() {
            return Err(Invalid);
        }
        if !inherited && profile == &home.join(".claude") {
            self.environment.remove("CLAUDE_CONFIG_DIR");
        } else {
            self.environment.insert(
                "CLAUDE_CONFIG_DIR".into(),
                profile.to_str().ok_or(Invalid)?.to_owned(),
            );
        }
        Ok(())
    }

    /// Prepare overrides for an editable launch. The application can
    /// inspect and revise this list before merging it.
    #[cfg(feature = "sessions")]
    #[must_use]
    pub fn overrides(&self) -> Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> {
        self.environment
            .iter()
            .map(|(key, value)| (key.into(), Some(value.into())))
            .collect()
    }
}
