//! Resolve package parts using a reviewed file inventory. The caller
//! checks physical containment, links, runtime compatibility and trust.
use super::{BTreeSet, Invalid, Parts, Path, PathBuf, Value, valid};

pub(super) fn relative(path: &str) -> bool {
    !path.contains(['\\', '%', ':', '?', '#'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case("node_modules")
        })
}

fn select<'a>(
    value: &'a Value,
    conditions: &[&str],
    depth: u8,
) -> Result<Option<&'a str>, Invalid> {
    if depth > 16 {
        return Err(Invalid);
    }
    match value {
        Value::String(path) => Ok(Some(path)),
        Value::Object(branches) => {
            for key in conditions.iter().copied().chain(["default"]) {
                if let Some(branch) = branches.get(key) {
                    return select(branch, conditions, depth + 1);
                }
            }
            Ok(None)
        }
        Value::Array(paths) => {
            for item in paths {
                if let Some(path) = select(item, conditions, depth + 1)? {
                    return Ok(Some(path));
                }
            }
            Ok(None)
        }
        Value::Null => Ok(None),
        _ => Err(Invalid),
    }
}

impl Parts {
    /// Prefer a declared server entry over the root export. Apply the
    /// host's condition order, then `default`. Do not guess an entry
    /// from root filenames when a package declares exports.
    ///
    /// # Errors
    /// Rejects invalid manifests, escapes, missing modules and unsupported
    /// sources.
    pub fn exported(
        root: &Path,
        manifest: &Value,
        files: &BTreeSet<PathBuf>,
        conditions: &[&str],
    ) -> Result<Self, Invalid> {
        if !root.is_absolute()
            || manifest["name"].as_str().is_none_or(|name| !valid(name))
            || conditions
                .iter()
                .any(|key| !valid(key) || key.starts_with('.'))
        {
            return Err(Invalid);
        }
        let exports = manifest.get("exports").ok_or(Invalid)?;
        let map = exports
            .as_object()
            .filter(|map| map.keys().any(|k| k.starts_with('.')));
        if map.is_some_and(|m| m.keys().any(|k| !k.starts_with('.'))) {
            return Err(Invalid);
        }
        let resolve = |key: &str| -> Result<Option<PathBuf>, Invalid> {
            let value = match map {
                Some(m) => m.get(key),
                None => (key == ".").then_some(exports),
            };
            let Some(value) = value else {
                return Ok(None);
            };
            let Some(raw) = select(value, conditions, 0)? else {
                return Ok(None);
            };
            let entry = raw
                .strip_prefix("./")
                .filter(|p| relative(p))
                .ok_or(Invalid)?;
            let path = root.join(entry);
            if !matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "mts" | "cts")
            ) {
                return Err(Invalid);
            }
            if !files.contains(&path) {
                return Err(Invalid);
            }
            Ok(Some(path))
        };
        let server = match resolve("./server")? {
            Some(file) => Some(file),
            None => resolve(".")?,
        };
        Ok(Self {
            server,
            rpc: resolve("./rpc")?,
        })
    }
}
