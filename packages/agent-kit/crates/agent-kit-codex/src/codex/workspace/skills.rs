use super::{Result, Value, invalid, label};
use serde_json::json;

/// A successful native plugin probe, including private marketplace errors.
pub struct Plugins {
    raw: Value,
    remote: bool,
}

impl Plugins {
    pub(in crate::codex) fn parse(raw: Value) -> Result<Self> {
        let mut remote = false;
        for market in raw["marketplaces"].as_array().ok_or_else(invalid)? {
            for plugin in market["plugins"].as_array().ok_or_else(invalid)? {
                let installed = plugin["installed"].as_bool().ok_or_else(invalid)?;
                let enabled = plugin["enabled"].as_bool().ok_or_else(invalid)?;
                let source = plugin["source"]["type"].as_str().ok_or_else(invalid)?;
                remote |= installed && enabled && source == "remote";
            }
        }
        Ok(Self { raw, remote })
    }

    /// A remote plugin may still be contributing skills after initialization.
    #[must_use]
    pub fn remote_enabled(&self) -> bool {
        self.remote
    }

    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.raw
    }
}

/// One directory's skills and scan diagnostics. Names may overlap across plugins.
pub struct Skills {
    cwd: String,
    rows: Vec<Skill>,
    errors: Vec<Value>,
}

impl Skills {
    pub(in crate::codex) fn parse(cwd: String, mut data: Value) -> Result<Self> {
        let entries = data["data"].as_array_mut().ok_or_else(invalid)?;
        let mut matches = entries.iter_mut().filter(|v| v["cwd"] == cwd);
        let entry = matches.next().ok_or_else(invalid)?;
        if matches.next().is_some() {
            return Err(invalid());
        }
        let Value::Array(skills) = entry["skills"].take() else {
            return Err(invalid());
        };
        let errors = match entry.get_mut("errors").map(Value::take) {
            Some(Value::Array(errors)) => errors,
            None => Vec::new(),
            _ => return Err(invalid()),
        };
        if skills.len() > 4096
            || errors.len() > 4096
            || errors
                .iter()
                .any(|e| !e["path"].is_string() || !e["message"].is_string())
        {
            return Err(invalid());
        }
        let rows = skills
            .into_iter()
            .map(Skill::parse)
            .collect::<Result<_>>()?;
        Ok(Self { cwd, rows, errors })
    }

    #[must_use]
    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    #[must_use]
    pub fn entries(&self) -> &[Skill] {
        &self.rows
    }

    /// Private diagnostics may contain file names and local configuration.
    #[must_use]
    pub fn errors(&self) -> &[Value] {
        &self.errors
    }
}

/// Native metadata. Paths, URLs and descriptions are untrusted input.
pub struct Skill {
    raw: Value,
    name: String,
    path: String,
    enabled: bool,
}

impl Skill {
    fn parse(raw: Value) -> Result<Self> {
        let name = raw["name"].as_str().ok_or_else(invalid)?;
        let path = raw["path"].as_str().ok_or_else(invalid)?;
        label(name)?;
        label(path)?;
        let enabled = raw["enabled"].as_bool().ok_or_else(invalid)?;
        Ok(Self {
            name: name.into(),
            path: path.into(),
            enabled,
            raw,
        })
    }

    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.raw
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    #[must_use]
    pub fn display_name(&self) -> Option<&str> {
        self.raw["interface"]["displayName"].as_str()
    }

    #[must_use]
    pub fn short_description(&self) -> Option<&str> {
        self.raw["shortDescription"]
            .as_str()
            .or_else(|| self.raw["interface"]["shortDescription"].as_str())
    }

    /// Project an approved, enabled selection onto a native input item.
    /// The caller must verify its profile, workspace, path and freshness.
    ///
    /// # Errors
    /// Refuses disabled entries.
    pub fn input(&self) -> Result<Value> {
        if !self.enabled {
            return Err(invalid());
        }
        Ok(json!({"type":"skill","name":self.name,"path":self.path}))
    }
}
