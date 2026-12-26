//! Which file is a checkout's project configuration: `--config PATH`, else
//! `<checkout>/hub.yml`, else `<checkout>/.config/hub.yml`. The two default
//! locations are never merged, and `hub.local.yml` is always the selected
//! base's sibling.

use super::Error;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The default base locations, in precedence order, relative to the checkout.
pub const DEFAULTS: [&str; 2] = ["hub.yml", ".config/hub.yml"];

/// The selected base and its sibling overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub base: PathBuf,
    pub local: PathBuf,
    /// The base as diagnostics and provenance name it: checkout-relative when
    /// it is inside the checkout, otherwise absolute.
    pub base_label: String,
    pub local_label: String,
    /// Whether `--config` chose the base.
    pub explicit: bool,
    /// Default locations that exist but were not selected.
    pub shadowed: Vec<String>,
}

impl Location {
    /// An explicitly chosen base that need not exist yet, as for initialization.
    #[must_use]
    pub fn for_base(checkout: &Path, base: PathBuf) -> Self {
        Self::new(checkout, base, true)
    }

    fn new(checkout: &Path, base: PathBuf, explicit: bool) -> Self {
        let local = base.with_file_name("hub.local.yml");
        let shadowed = DEFAULTS
            .iter()
            .filter(|name| {
                let path = checkout.join(name);
                path != base && path.symlink_metadata().is_ok()
            })
            .map(|name| (*name).to_owned())
            .collect();
        Self {
            base_label: label(checkout, &base),
            local_label: label(checkout, &local),
            base,
            local,
            explicit,
            shadowed,
        }
    }

    /// What inspection reports about the selection.
    #[must_use]
    pub fn view(&self) -> Value {
        json!({"file": self.base_label, "local_file": self.local_label,
            "explicit": self.explicit, "shadowed": self.shadowed})
    }
}

/// `path` as diagnostics and records name it: relative to `checkout` with `/`
/// between folders on every host when it is inside, otherwise as given.
#[must_use]
pub fn label(checkout: &Path, path: &Path) -> String {
    match path.strip_prefix(checkout) {
        Ok(relative) if cfg!(windows) => relative.to_string_lossy().replace('\\', "/"),
        Ok(relative) => relative.to_string_lossy().into_owned(),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// The configuration of `checkout`: the explicit file when given, which must
/// exist, else the first default location that exists. An existing default
/// wins even when it is invalid; its reader reports why. `None` means the
/// checkout has no configuration.
pub fn select(checkout: &Path, explicit: Option<&Path>) -> Result<Option<Location>, Error> {
    if let Some(path) = explicit {
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            checkout.join(path)
        };
        let location = Location::new(checkout, path, true);
        if location.base.symlink_metadata().is_err() {
            return Err(Error::new(
                &location.base_label,
                "/",
                "the --config file does not exist",
            ));
        }
        return Ok(Some(location));
    }
    Ok(DEFAULTS
        .iter()
        .map(|name| checkout.join(name))
        .find(|path| path.symlink_metadata().is_ok())
        .map(|path| Location::new(checkout, path, false)))
}

/// Whether `directory` holds project configuration at a default location,
/// valid or not: the boundary project and agent-configuration discovery stop at.
#[must_use]
pub fn present(directory: &Path) -> bool {
    DEFAULTS
        .iter()
        .any(|name| directory.join(name).symlink_metadata().is_ok())
}

/// Whether `checkout` has configuration for this invocation: the explicit file
/// counts whether or not it exists, so a missing one refuses instead of being
/// treated as no configuration.
#[must_use]
pub fn configured(checkout: &Path, explicit: Option<&Path>) -> bool {
    explicit.is_some() || present(checkout)
}

/// Resolve a `--config` or MCP `config` argument against the invoking client's
/// directory; the manager never resolves it against its own.
#[must_use]
pub fn absolute(path: &Path, cwd: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_wins_over_grouped_and_an_explicit_file_over_both() {
        let temp = tempfile::TempDir::new().unwrap();
        let checkout = temp.path();
        assert_eq!(select(checkout, None).unwrap(), None);
        std::fs::create_dir(checkout.join(".config")).unwrap();
        std::fs::write(checkout.join(".config/hub.yml"), "").unwrap();
        let grouped = select(checkout, None).unwrap().unwrap();
        assert_eq!(grouped.base_label, ".config/hub.yml");
        assert_eq!(grouped.local_label, ".config/hub.local.yml");
        assert_eq!(grouped.shadowed, [] as [String; 0]);
        std::fs::write(checkout.join("hub.yml"), "").unwrap();
        let root = select(checkout, None).unwrap().unwrap();
        assert_eq!(root.base_label, "hub.yml");
        assert_eq!(root.local_label, "hub.local.yml");
        assert_eq!(root.shadowed, [".config/hub.yml"]);
        std::fs::write(checkout.join("other.yml"), "").unwrap();
        let explicit = select(checkout, Some(&checkout.join("other.yml")))
            .unwrap()
            .unwrap();
        assert!(explicit.explicit);
        assert_eq!(explicit.local_label, "hub.local.yml");
        assert_eq!(explicit.shadowed, ["hub.yml", ".config/hub.yml"]);
        let missing = select(checkout, Some(Path::new("absent.yml"))).unwrap_err();
        assert_eq!(missing.source_file, "absent.yml");
    }
}
