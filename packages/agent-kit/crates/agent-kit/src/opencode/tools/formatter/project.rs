//! Inspect only project facts selected by the host, without searching parent directories.
use super::{Error, Requirement};
use crate::{document, storage::LIMIT};
use std::collections::BTreeSet;

impl Requirement {
    /// Package to resolve through an approved npm installation. An explicit
    /// command override uses its own executable, even for a known preset.
    #[must_use]
    pub fn npm_package(self) -> Option<&'static str> {
        match self {
            Self::Package(name @ ("oxfmt" | "prettier")) => Some(name),
            Self::Biome => Some("@biomejs/biome"),
            _ => None,
        }
    }

    /// Arguments for a separate, host-approved capability check.
    #[must_use]
    pub fn probe(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Air => Some(&["--help"]),
            Self::Uv => Some(&["format", "--help"]),
            _ => None,
        }
    }
}

/// Supply only names and manifest data from reviewed directories.
/// Air and uv capabilities come from host-approved executable probes.
#[derive(Default)]
pub struct Project {
    pub files: BTreeSet<String>,
    pub packages: BTreeSet<String>,
    pub air_formatter: bool,
    pub uv_format: bool,
    pub ruff_configured: bool,
}

impl Project {
    /// Build a fresh snapshot from host-reviewed (basename, text) pairs in
    /// nearest-to-farthest directory order, ending at the worktree boundary.
    /// Node and Composer collect dependencies across manifests. Each Python
    /// source name contributes only its closest file, even when empty.
    /// Supply empty text for presence-only markers. No files are opened.
    ///
    /// # Errors
    /// Rejects invalid inputs to [`Self::observe`] and aggregate data
    /// beyond the storage limit. No partial snapshot escapes on error.
    pub fn from_ancestors<'a>(
        sources: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<Self, Error> {
        let mut project = Self::default();
        let mut remaining = LIMIT;
        for (name, text) in sources {
            remaining = remaining
                .checked_sub(name.len() as u64)
                .and_then(|left| left.checked_sub(text.len() as u64))
                .ok_or(Error::Limit)?;
            if matches!(name, "pyproject.toml" | "Pipfile" | "requirements.txt")
                && project.files.contains(name)
            {
                continue;
            }
            project.observe(name, text)?;
        }
        Ok(project)
    }

    /// Record the result of an authorized [`Requirement::probe`]. No
    /// output is retained. A failed recheck withdraws prior evidence.
    pub fn record_probe(&mut self, kind: Requirement, success: bool, stdout: &str) {
        match kind {
            Requirement::Air => {
                self.air_formatter = success
                    && stdout.lines().next().is_some_and(|line| {
                        line.contains("R language") && line.contains("formatter")
                    });
            }
            Requirement::Uv => self.uv_format = success,
            _ => {}
        }
    }

    /// Add evidence from a selected project file. For Python pass only
    /// the nearest file per name. Rebuild the snapshot when files change.
    ///
    /// # Errors
    /// Refuses paths, overlarge text and invalid package manifests.
    pub fn observe(&mut self, name: &str, text: &str) -> Result<(), Error> {
        if name.is_empty() || matches!(name, "." | "..") || name.contains(['/', '\\', '\0']) {
            return Err(Error::Target);
        }
        if text.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        match name {
            "package.json" => {
                self.dependencies(text, &["dependencies", "devDependencies"], |p| {
                    matches!(p, "prettier" | "oxfmt")
                })?;
            }
            "composer.json" => {
                self.dependencies(text, &["require", "require-dev"], |p| p == "laravel/pint")?;
            }
            "pyproject.toml" | "Pipfile" | "requirements.txt" => {
                self.ruff_configured |= text.contains("ruff");
            }
            _ => {}
        }
        self.files.insert(name.to_owned());
        Ok(())
    }

    /// Include Node or Composer dependencies without executing the project.
    ///
    /// # Errors
    /// Rejects malformed manifests, duplicate fields and overlarge inputs.
    pub fn manifest(&mut self, text: &str) -> Result<(), Error> {
        if text.len() as u64 > LIMIT {
            return Err(Error::Limit);
        }
        self.dependencies(
            text,
            &[
                "dependencies",
                "devDependencies",
                "optionalDependencies",
                "peerDependencies",
                "require",
                "require-dev",
            ],
            |_| true,
        )
    }

    fn dependencies(
        &mut self,
        text: &str,
        fields: &[&str],
        include: impl Fn(&str) -> bool,
    ) -> Result<(), Error> {
        let manifest = document::parse_json_object(text).map_err(|_| Error::Input)?;
        let mut packages = BTreeSet::new();
        for &field in fields {
            if let Some(entries) = manifest.get(field) {
                for (key, version) in entries.as_object().ok_or(Error::Input)? {
                    if !version.is_string() {
                        return Err(Error::Input);
                    }
                    if include(key) {
                        packages.insert(key.clone());
                    }
                }
            }
        }
        self.packages.append(&mut packages);
        Ok(())
    }

    /// Check additional project requirements. The caller still verifies
    /// the executable, its dependencies and the execution environment.
    #[must_use]
    pub fn supports(&self, requirement: Requirement) -> bool {
        match requirement {
            Requirement::Executable => true,
            Requirement::Package(name) => self.packages.contains(name),
            Requirement::Config(name) => self.files.contains(name),
            Requirement::Biome => {
                self.files.contains("biome.json") || self.files.contains("biome.jsonc")
            }
            Requirement::Ruff => {
                self.ruff_configured
                    || self.files.contains(".ruff.toml")
                    || self.files.contains("ruff.toml")
                    || self.packages.contains("ruff")
            }
            Requirement::Air => self.air_formatter,
            Requirement::Uv => self.uv_format,
        }
    }
}
