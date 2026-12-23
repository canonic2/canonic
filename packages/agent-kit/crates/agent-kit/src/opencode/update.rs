//! Reviewed update of one `OpenCode` provider and its command identity.
use super::Provider;
use jsonc_parser::cst::{CstInputValue, CstRootNode};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

type Result<T> = std::result::Result<T, &'static str>;

const READ: &str = "cannot read the global OpenCode configuration";
const WRITE: &str = "cannot update the global OpenCode configuration";
const INVALID: &str = "invalid OpenCode configuration, expected a JSON or JSONC object";
const CONFLICT: &str = "existing provider or identity differs, leaving OpenCode unchanged";

// Only convert our generated entries. Existing comments, formatting and
// unrelated config belong to the user and are retained by the syntax tree.
fn input(value: &Value) -> Result<CstInputValue> {
    match value {
        Value::String(s) => Ok(s.as_str().into()),
        Value::Object(obj) => Ok(CstInputValue::Object(
            obj.iter()
                .map(|(k, v)| Ok((k.clone(), input(v)?)))
                .collect::<Result<_>>()?,
        )),
        Value::Array(items) => Ok(CstInputValue::Array(
            items.iter().map(input).collect::<Result<_>>()?,
        )),
        _ => Err(INVALID),
    }
}

fn local_port_change(old: &Value, new: &str) -> bool {
    fn port(url: &str) -> Option<u16> {
        url.strip_prefix("http://127.0.0.1:")?
            .strip_suffix("/v1")?
            .parse::<u16>()
            .ok()
            .filter(|&n| n > 0)
    }
    old.as_str().and_then(port).is_some() && port(new).is_some()
}

fn merge(source: &str, spec: &Provider<'_>, command: &[&str]) -> Result<String> {
    let doc =
        CstRootNode::parse(source, &jsonc_parser::ParseOptions::default()).map_err(|_| INVALID)?;
    let root = doc.object_value_or_create().ok_or(INVALID)?;
    let mut provider = spec.discovery_provider();
    provider["identity"] = spec.id.into();
    let identity = json!({"name":spec.name,"type":"command","command":command});
    for (section, entry) in [("identities", identity), ("providers", provider)] {
        let map = root.object_value_or_create(section).ok_or(INVALID)?;
        if let Some(prop) = map.get(spec.id) {
            let current = prop.to_serde_value().ok_or(CONFLICT)?;
            if current == entry {
                continue;
            }
            // Allow a re-install after a local port change, with the same identity.
            let mut expected = entry.clone();
            if section == "providers"
                && local_port_change(&current["settings"]["baseURL"], spec.base_url)
            {
                expected["settings"]["baseURL"] = current["settings"]["baseURL"].clone();
            }
            if current != expected {
                return Err(CONFLICT);
            }
            prop.set_value(input(&entry)?);
        } else {
            map.append(spec.id, input(&entry)?);
        }
    }
    Ok(doc.to_string())
}

/// Stage an additive change under an exclusive directory lock. Drop to cancel.
pub struct Update {
    path: PathBuf,
    before: Option<String>,
    pending: Option<NamedTempFile>,
    _lock: fs::File,
}

fn read(path: &Path) -> Result<Option<String>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => fs::read_to_string(path).map(Some).map_err(|_| READ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err("expected a regular OpenCode configuration file"),
    }
}

impl Update {
    /// Stage a command identity and provider, preserving unrelated JSONC.
    ///
    /// # Errors
    /// Rejects invalid input, ambiguity, competing updates and conflicting entries.
    pub fn prepare(dir: &Path, spec: &Provider<'_>, command: &[&str]) -> Result<Self> {
        if spec.id.is_empty()
            || spec.name.is_empty()
            || spec.base_url.is_empty()
            || command.first().is_none_or(|s| s.is_empty())
        {
            return Err(INVALID);
        }
        fs::create_dir_all(dir).map_err(|_| WRITE)?;
        let lock = fs::File::open(dir).map_err(|_| READ)?;
        lock.try_lock()
            .map_err(|_| "OpenCode configuration directory is busy")?;
        let json = dir.join("opencode.json");
        let jsonc = dir.join("opencode.jsonc");
        let (path, before) = match (read(&json)?, read(&jsonc)?) {
            (Some(_), Some(_)) => {
                return Err(
                    "both opencode.json and opencode.jsonc exist, choose one global config before installing",
                );
            }
            (None, Some(data)) => (jsonc, Some(data)),
            (data, None) => (json, data),
        };
        let output = merge(
            before
                .as_deref()
                .unwrap_or("{\n  \"$schema\": \"https://opencode.ai/config.json\"\n}\n"),
            spec,
            command,
        )?;
        let pending = if before.as_ref() == Some(&output) {
            None
        } else {
            let mut file = NamedTempFile::new_in(dir).map_err(|_| WRITE)?;
            file.write_all(output.as_bytes()).map_err(|_| WRITE)?;
            crate::storage::sync(file.as_file()).map_err(|_| WRITE)?;
            Some(file)
        };
        Ok(Self {
            path,
            before,
            pending,
            _lock: lock,
        })
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Publish only if the configuration has not changed since preparation.
    ///
    /// # Errors
    /// Fails on a competing edit or a filesystem error.
    pub fn publish(self) -> Result<()> {
        let other = if self.path.extension().is_some_and(|e| e == "json") {
            "jsonc"
        } else {
            "json"
        };
        if read(&self.path.with_extension(other))?.is_some() || read(&self.path)? != self.before {
            return Err("OpenCode configuration changed during setup, retry installation");
        }
        if let Some(file) = self.pending {
            if self.before.is_none() {
                file.persist_noclobber(&self.path).map_err(|_| WRITE)?;
            } else {
                file.persist(&self.path).map_err(|_| WRITE)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NAME: &str = "acme";
    fn prepare(dir: &Path, url: &str, bin: &str, account: &str) -> Result<Update> {
        Update::prepare(
            dir,
            &Provider {
                id: NAME,
                name: "Acme",
                base_url: url,
            },
            &[bin, "opencode", "credential", account],
        )
    }

    const URL: &str = "http://127.0.0.1:8743/v1";
    const BIN: &str = "/Applications/Test Folder/acme";

    #[test]
    fn install_is_additive_private_and_repeatable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.jsonc");
        fs::write(
            &path,
            r#"{
  // Keep my provider and default
  "model":"other/main",
  "providers":{"other":{"name":"Original"},},
  "identities":{"personal":{"name":"Original"}},
}"#,
        )
        .unwrap();
        let install = || {
            prepare(dir.path(), URL, BIN, "account")
                .unwrap()
                .publish()
                .unwrap();
        };
        install();
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.contains("// Keep my provider and default"));
        assert!(!written.contains("ACME_TOKEN"));
        let result = CstRootNode::parse(&written, &jsonc_parser::ParseOptions::default())
            .unwrap()
            .to_serde_value()
            .unwrap();
        assert_eq!(result["model"], "other/main");
        assert_eq!(result["providers"]["other"]["name"], "Original");
        assert_eq!(result["identities"]["personal"]["name"], "Original");
        assert!(result.get("policies").is_none());
        assert_eq!(
            result["identities"][NAME]["command"],
            json!([BIN, "opencode", "credential", "account"])
        );
        let provider = &result["providers"][NAME];
        assert_eq!(provider["settings"], json!({"baseURL":URL}));
        assert_eq!(provider["identity"], NAME);
        assert_eq!(provider["discovery"]["format"], "openrouter");
        install();
        assert_eq!(fs::read_to_string(&path).unwrap(), written);
        assert!(prepare(dir.path(), URL, BIN, "another").is_err());
        assert!(prepare(dir.path(), "https://example.test/v1", BIN, "account").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), written);
    }

    #[test]
    fn install_rejects_conflicts_and_concurrent_edits() {
        let dir = tempfile::tempdir().unwrap();
        let prepare = || self::prepare(dir.path(), URL, BIN, "account");
        let first = prepare().unwrap();
        assert!(prepare().is_err());
        let path = first.path.clone();
        fs::write(&path, "{}").unwrap();
        assert!(first.publish().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        for bad in [
            "[]",
            "{",
            r#"{"providers":{"acme":{"name":"mine"}}}"#,
            r#"{"identities":{"acme":{"name":"mine"}}}"#,
        ] {
            fs::write(&path, bad).unwrap();
            assert!(prepare().is_err());
            assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        }
    }

    #[test]
    fn creates_json_and_can_move_to_a_new_loopback_port() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.json");
        for url in [URL, "http://127.0.0.1:9009/v1"] {
            prepare(dir.path(), url, BIN, "account")
                .unwrap()
                .publish()
                .unwrap();
            let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            assert_eq!(doc["providers"][NAME]["settings"]["baseURL"], url);
        }
    }
}
