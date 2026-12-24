//! Build ordered, direct-argument formatter commands after a reviewed edit.
//! A configured command has no authority to run itself.
mod presets;
mod project;
pub use project::Project;
#[cfg(feature = "sessions")]
mod run;

use super::Error;
use crate::opencode::config::Settings;
use presets::{BUILTINS, Builtin};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Component, Path},
    process::Command,
};

#[cfg(feature = "sessions")]
pub use run::{Attempt, Report, Status};

/// Additional project evidence for a built-in command. Verify the executable
/// itself in every case, including commands supplied by project settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Requirement {
    Executable,
    /// A dependency in the selected project manifest.
    Package(&'static str),
    Config(&'static str),
    /// A project Biome configuration. Resolve and verify the CLI separately.
    Biome,
    /// A Ruff configuration or declared dependency.
    Ruff,
    /// Confirm the executable identifies itself as the R formatter.
    Air,
    /// Confirm support for the format subcommand.
    Uv,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Override {
    command: Vec<String>,
    extensions: Vec<String>,
    environment: BTreeMap<String, String>,
    disabled: bool,
}

/// One enabled entry. Arguments, paths and environment may contain private data.
pub struct Entry {
    pub name: String,
    pub requirement: Requirement,
    pub argv: Vec<String>,
    pub extensions: Vec<String>,
    pub environment: BTreeMap<String, String>,
}

impl Entry {
    fn build(
        name: &str,
        preset: Option<&Builtin>,
        value: Option<&Value>,
    ) -> Result<Option<Self>, Error> {
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            return Err(Error::Input);
        }
        let mut settings: Override = match value {
            Some(v) if v.is_object() => {
                serde_json::from_value(v.clone()).map_err(|_| Error::Input)?
            }
            None => Override::default(),
            _ => return Err(Error::Input),
        };
        if settings.disabled {
            return Ok(None);
        }
        let mut requirement = Requirement::Executable;
        if let Some(builtin) = preset {
            if matches!(name, "prettier" | "oxfmt" | "biome") {
                settings
                    .environment
                    .entry("BUN_BE_BUN".into())
                    .or_insert_with(|| "1".into());
            }
            if value.is_none_or(|v| v.get("command").is_none()) {
                let command = if name == "pint" {
                    "./vendor/bin/pint"
                } else {
                    name
                };
                settings.command.push(command.into());
                settings
                    .command
                    .extend(builtin.arguments.iter().map(|s| (*s).to_owned()));
                requirement = builtin.requirement;
            }
            if value.is_none_or(|v| v.get("extensions").is_none()) {
                settings.extensions = builtin
                    .extensions
                    .split_ascii_whitespace()
                    .map(str::to_owned)
                    .collect();
            }
        }
        if settings.extensions.is_empty() || settings.command.is_empty() {
            return Ok(None);
        }
        if settings.command[0].trim().is_empty()
            || settings.command.iter().any(|v| v.contains('\0'))
            || settings
                .extensions
                .iter()
                .any(|s| !s.starts_with('.') || s.contains(['/', '\\', '\0']))
            || settings
                .environment
                .iter()
                .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
        {
            return Err(Error::Input);
        }
        Ok(Some(Self {
            name: name.into(),
            requirement,
            argv: settings.command,
            extensions: settings.extensions,
            environment: settings.environment,
        }))
    }

    /// Bind an approved, absolute executable with a caller-selected base
    /// environment. Review the resulting command and confine it before use.
    ///
    /// # Errors
    /// Refuses relative paths, traversal, NUL bytes and non-UTF-8 file names.
    pub fn command(
        &self,
        executable: &Path,
        directory: &Path,
        file: &Path,
        base: &BTreeMap<String, String>,
    ) -> Result<Command, Error> {
        for path in [executable, directory, file] {
            if !path.is_absolute()
                || path.components().any(|c| c == Component::ParentDir)
                || path.as_os_str().as_encoded_bytes().contains(&0)
            {
                return Err(Error::Target);
            }
        }
        let path = file.to_str().ok_or(Error::Target)?;
        let mut command = Command::new(executable);
        command
            .current_dir(directory)
            .env_clear()
            .envs(base)
            .envs(&self.environment);
        let mut remaining = crate::storage::LIMIT;
        for value in self.argv.iter().skip(1) {
            let bytes = if value.contains("$FILE") {
                (value.len() - "$FILE".len())
                    .checked_add(path.len())
                    .ok_or(Error::Limit)?
            } else {
                value.len()
            };
            remaining = remaining.checked_sub(bytes as u64).ok_or(Error::Limit)?;
            command.arg(value.replacen("$FILE", path, 1));
        }
        Ok(command)
    }
}

/// Built-ins keep their declaration positions. Custom entries run afterwards
/// in the order in which their names first appear in the effective object.
pub struct Formatters(Vec<Entry>);

impl Formatters {
    /// Select built-ins and overrides from a resolved configuration.
    ///
    /// # Errors
    /// Rejects malformed entries. Disabled or incomplete entries are inert.
    pub fn resolve(settings: &Settings) -> Result<Self, Error> {
        let fields = match settings.values().get("formatter") {
            None | Some(Value::Bool(false)) => return Ok(Self(vec![])),
            Some(Value::Bool(true)) => None,
            Some(Value::Object(map)) => Some(map),
            _ => return Err(Error::Input),
        };
        let mut result = vec![];
        for preset in BUILTINS {
            let value = fields.and_then(|map| map.get(preset.name));
            if let Some(entry) = Entry::build(preset.name, Some(preset), value)? {
                result.push(entry);
            }
        }
        if let Some(fields) = fields {
            for (name, value) in fields {
                if !BUILTINS.iter().any(|b| b.name == name)
                    && let Some(entry) = Entry::build(name, None, Some(value))?
                {
                    result.push(entry);
                }
            }
        }
        Ok(Self(result))
    }

    /// Inspect the complete configured order before selecting a file.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.0
    }

    /// Match exactly the final extension, preserving case and command order.
    pub fn matching(&self, file: &Path) -> impl Iterator<Item = &Entry> {
        let extension = file
            .extension()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty());
        self.0.iter().filter(move |entry| {
            extension.is_some_and(|suffix| {
                entry
                    .extensions
                    .iter()
                    .any(|item| item.strip_prefix('.') == Some(suffix))
            })
        })
    }
}
