//! Explicit, offline `OpenCode` 2.x publication under `mcp.servers`.
//! Compare with the application's last published value before every edit.
use super::{Endpoint, Mode, Plan};
use crate::{
    Format, document,
    entries::{self, Connection},
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid OpenCode MCP server configuration")]
    Settings,
    #[error("unexpected or ambiguous OpenCode configuration document")]
    Document,
    #[error("OpenCode MCP entry conflicts with another definition or has changed")]
    Conflict,
}

/// Omitted fields stay omitted, including the server's enabled state.
#[derive(Clone, Copy, Default)]
pub struct Options {
    pub disabled: Option<bool>,
    pub codemode: Option<bool>,
    pub pool: Option<bool>,
    pub protocol: Option<Mode>,
    pub startup_ms: Option<u64>,
    pub catalog_ms: Option<u64>,
    pub execution_ms: Option<u64>,
}

/// A private, unexpanded entry. May contain credentials and command arguments.
pub struct Entry(Value);

impl Entry {
    /// Convert one reviewed server from the direct `mcp.<name>` layout.
    /// Keep references unexpanded and protocol choices explicit. Use
    /// [`Edit::Migrate`] with the original receipt to publish separately.
    ///
    /// # Errors
    /// Rejects unsupported fields, ambiguous OAuth aliases and incomplete
    /// entries. For layered documents use the native configuration review.
    pub fn from_legacy(legacy: &Value) -> Result<Self, Error> {
        let mut fields = legacy.as_object().ok_or(Error::Settings)?.clone();
        if ["disabled", "pool", "identity"]
            .iter()
            .any(|key| fields.contains_key(*key))
        {
            return Err(Error::Settings);
        }
        if let Some(enabled) = fields.shift_remove("enabled") {
            fields.insert(
                "disabled".into(),
                Value::Bool(!enabled.as_bool().ok_or(Error::Settings)?),
            );
        }
        if let Some(timeout) = fields.get_mut("timeout") {
            let ms = timeout.as_u64().ok_or(Error::Settings)?;
            *timeout = json!({"startup":ms,"catalog":ms,"execution":ms});
        }
        if let Some(auth) = fields.get_mut("oauth").and_then(Value::as_object_mut) {
            if auth.contains_key("auth_server_metadata_url") {
                return Err(Error::Settings);
            }
            for (source, target) in [
                ("clientId", "client_id"),
                ("clientSecret", "client_secret"),
                ("callbackPort", "callback_port"),
                ("redirectUri", "redirect_uri"),
            ] {
                if let Some(field) = auth.shift_remove(source)
                    && auth.insert(target.into(), field).is_some()
                {
                    return Err(Error::Conflict);
                }
            }
        }
        Self::parse(Value::Object(fields))
    }

    /// Encode a resolved native connection without adding a product policy.
    /// Use `parse` for additional OAuth fields, explicit OAuth disabling and
    /// custom identity. No references are expanded during publication.
    ///
    /// # Errors
    /// Rejects unrepresentable transports or invalid settings.
    pub fn encode(connection: &Connection<'_>, options: Options) -> Result<Self, Error> {
        let mut native =
            entries::encode("opencode", "server", connection).map_err(|_| Error::Settings)?;
        let object = native.as_object_mut().ok_or(Error::Settings)?;
        object.remove("enabled");
        if let Connection::Http {
            oauth: Some(oauth), ..
        } = connection
        {
            object.insert(
                "oauth".into(),
                json!({
                    "client_id":oauth.client_id,
                    "redirect_uri":oauth.callback_url,
                    "callback_port":oauth.callback_port,
                }),
            );
        }
        for (name, value) in [
            ("disabled", options.disabled),
            ("pool", options.pool),
            ("codemode", options.codemode),
        ] {
            if let Some(value) = value {
                object.insert(name.into(), value.into());
            }
        }
        if let Some(mode) = options.protocol {
            let protocol = match mode {
                Mode::Auto => "auto",
                Mode::Legacy => "legacy",
                Mode::Discover => "2026-07-28",
            };
            object.insert("protocol".into(), protocol.into());
        }
        for (name, value) in [
            ("startup", options.startup_ms),
            ("catalog", options.catalog_ms),
            ("execution", options.execution_ms),
        ] {
            if let Some(value) = value {
                native["timeout"][name] = value.into();
            }
        }
        Self::parse(native)
    }

    /// Check unexpanded field types. Verify effective paths, destinations,
    /// settings and sign-in independently after expansion.
    ///
    /// # Errors
    /// Rejects unknown fields and malformed connection settings.
    pub fn parse(value: Value) -> Result<Self, Error> {
        let plan = Plan::decode(&json!({"servers":{"entry":value}}), "entry")
            .map_err(|_| Error::Settings)?;
        match plan.endpoint() {
            Endpoint::Local { command, .. }
                if command.first().is_none_or(|s| s.trim().is_empty()) =>
            {
                return Err(Error::Settings);
            }
            Endpoint::Remote { url, .. } if url.trim().is_empty() => return Err(Error::Settings),
            _ => {}
        }
        if value.get("identity").is_some_and(|v| !v.is_string()) {
            return Err(Error::Settings);
        }
        if let Some(oauth) = value.get("oauth").filter(|v| *v != false) {
            for (name, field) in oauth.as_object().ok_or(Error::Settings)? {
                match name.as_str() {
                    "client_id"
                    | "client_secret"
                    | "scope"
                    | "redirect_uri"
                    | "auth_server_metadata_url"
                        if field.is_string() => {}
                    "callback_port" if matches!(field.as_u64(), Some(1..=65535)) => {}
                    _ => return Err(Error::Settings),
                }
            }
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn value(&self) -> &Value {
        &self.0
    }
}

#[derive(Clone, Copy)]
pub enum Edit<'a> {
    Create(&'a Entry),
    Replace {
        published: &'a Value,
        next: &'a Entry,
    },
    Remove {
        published: &'a Value,
    },
    /// Move a reviewed, owned entry directly under `mcp` into `mcp.servers`.
    /// Pass the full replacement explicitly, including migrated settings.
    Migrate {
        legacy: &'a Value,
        next: &'a Entry,
    },
}

/// Prepare a single edit. The application owns the prior receipt and
/// file-level concurrency check. Publish only against this exact source.
///
/// # Errors
/// Refuses unowned or edited entries, v1 shadows and ambiguous paths.
/// A successful removal never reveals a legacy entry of the same name.
pub fn edit(source: &str, format: Format, name: &str, edit: Edit<'_>) -> Result<String, Error> {
    if !matches!(format, Format::Json | Format::Jsonc) {
        return Err(Error::Document);
    }
    if name.trim().is_empty() || name.chars().any(char::is_control) {
        return Err(Error::Settings);
    }
    let doc = document::Prepared::parse(source, format).map_err(|_| Error::Document)?;
    let read = |key| doc.entry("mcp", key).map_err(|_| Error::Document);
    if let Some(container) = read("servers")? {
        let map = container.as_object().ok_or(Error::Conflict)?;
        if !map.values().all(Value::is_object) {
            return Err(Error::Conflict);
        }
    }
    if let Some(timeout) = read("timeout")? {
        super::Timeouts::default()
            .apply(Some(&timeout))
            .map_err(|_| Error::Conflict)?;
    }
    let legacy = match name {
        "servers" | "timeout" => None,
        _ => read(name)?,
    };
    let (expected, next) = match edit {
        Edit::Migrate {
            legacy: receipt,
            next,
        } if receipt.is_object() && legacy.as_ref() == Some(receipt) => (None, Some(next)),
        Edit::Migrate { .. } => return Err(Error::Conflict),
        _ if legacy.is_some() => return Err(Error::Conflict),
        Edit::Create(next) => (None, Some(next)),
        Edit::Replace { published, next } => (Some(published), Some(next)),
        Edit::Remove { published } => (Some(published), None),
    };
    let target = if legacy.is_some() {
        let (_, moved) = doc.edit("mcp", name, None).map_err(|_| Error::Document)?;
        document::Prepared::parse(moved, format).map_err(|_| Error::Document)?
    } else {
        doc
    };
    let (previous, after) = target
        .edit_path(&["mcp", "servers"], name, next.map(Entry::value))
        .map_err(|_| Error::Document)?;
    if previous.as_ref() != expected {
        return Err(Error::Conflict);
    }
    Ok(after)
}
