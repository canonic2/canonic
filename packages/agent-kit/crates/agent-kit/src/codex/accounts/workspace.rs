use super::{Client, Operation, Result, Value, json};
use crate::codex::workspace::label;

impl Client {
    /// Use no working directory for shared settings. A directory opts in to
    /// project config. Both responses may contain private credentials.
    ///
    /// # Errors
    /// Requires a ready connection, valid optional scope and free request slot.
    pub fn config(&mut self, cwd: Option<&str>, include_layers: bool) -> Result<Value> {
        let mut params = json!({"includeLayers":include_layers});
        if let Some(dir) = cwd {
            label(dir)?;
            params["cwd"] = json!(dir);
        }
        let frame = self.request_at(Operation::Config, Some(params), cwd.map(str::to_owned))?;
        if cwd.is_none() {
            self.configured_effort = None;
        }
        Ok(frame)
    }

    /// Read managed requirements independently of the effective configuration.
    ///
    /// # Errors
    /// Requires a ready connection and free request slot.
    pub fn requirements(&mut self) -> Result<Value> {
        self.request(Operation::Requirements, None)
    }

    /// Inspect installed plugins without changing or installing any package.
    ///
    /// # Errors
    /// Requires a ready connection and free request slot.
    pub fn installed_plugins(&mut self) -> Result<Value> {
        self.request(Operation::Plugins, Some(json!({})))
    }

    /// Whether the server announced a skill change on this account connection.
    #[must_use]
    pub fn skills_announced(&self) -> bool {
        self.skills_announced
    }

    /// Scan one exact directory. Concurrent scans for other directories
    /// remain independent. A change during the scan supersedes its reply.
    ///
    /// # Errors
    /// Requires a valid directory, ready connection and free request slot.
    pub fn skills(&mut self, cwd: &str, force_reload: bool) -> Result<Value> {
        label(cwd)?;
        let mut params = json!({"cwds":[cwd]});
        if force_reload {
            params["forceReload"] = json!(true);
        }
        self.request_at(Operation::Skills, Some(params), Some(cwd.to_owned()))
    }
}
