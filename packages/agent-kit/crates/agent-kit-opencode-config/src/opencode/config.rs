//! Resolve explicitly admitted JSONC inputs without reading any ambient files,
//! accounts or variables. Rebuild the whole snapshot when sources change.
use super::{
    definitions::{Catalog, FileKind, Invalid, merge},
    policy::{Policies, Source},
};
use crate::{document, storage::LIMIT};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub mod flags;
pub use flags::Release;
pub mod managed;
pub mod normalize;
pub mod origin;
#[cfg(feature = "relay")]
pub mod schema;
mod variables;
pub mod watch;

pub struct Candidate {
    pub source: Source,
    pub directory: PathBuf,
}

/// Each root has two possible files. The caller selects the admitted files
/// and decides how to treat links, missing files and conflicting spellings.
impl Candidate {
    #[must_use]
    pub fn files(&self) -> [PathBuf; 2] {
        ["opencode.json", "opencode.jsonc"].map(|name| self.directory.join(name))
    }
}

pub(super) fn root(path: &Path) -> Result<(), Invalid> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(Invalid);
    }
    Ok(())
}

/// Plan configuration discovery inside a host-selected inclusive boundary.
/// Global and system arguments are explicit configuration directories.
///
/// # Errors
/// Refuses relative roots, parent traversals and out-of-scope directories.
pub fn candidates(
    cwd: &Path,
    boundary: &Path,
    global: Option<&Path>,
    system: Option<&Path>,
) -> Result<Vec<Candidate>, Invalid> {
    for path in [Some(cwd), Some(boundary), global, system]
        .into_iter()
        .flatten()
    {
        root(path)?;
    }
    if !cwd.starts_with(boundary) {
        return Err(Invalid);
    }
    let mut result = vec![];
    if let Some(directory) = global {
        result.push(Candidate {
            source: Source::Global,
            directory: directory.to_owned(),
        });
    }
    let ancestors: Vec<_> = cwd
        .ancestors()
        .take_while(|p| p.starts_with(boundary))
        .collect();
    for hidden in [false, true] {
        for (i, path) in ancestors.iter().rev().enumerate() {
            result.push(if hidden {
                Candidate {
                    source: Source::Hidden(i),
                    directory: path.join(".opencode"),
                }
            } else {
                Candidate {
                    source: Source::Project(i),
                    directory: path.to_path_buf(),
                }
            });
        }
    }
    if let Some(directory) = system {
        result.push(Candidate {
            source: Source::System,
            directory: directory.to_owned(),
        });
    }
    Ok(result)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reference<'a> {
    Environment(&'a str),
    File(&'a str),
}

/// A source is assigned by the embedding application. Supplying JSON cannot
/// mark a layer as managed or choose an arbitrary file reader.
#[derive(Clone)]
pub struct Layer {
    source: Source,
    settings: Value,
    delivery: Option<String>,
}

impl Layer {
    /// Load a reviewed agent or command relative to its definition directory.
    /// Supply this layer beside JSON layers at the same configuration source.
    ///
    /// # Errors
    /// Rejects invalid names, non-Markdown paths and malformed metadata.
    pub fn markdown(
        source: Source,
        kind: FileKind,
        path: &str,
        text: &str,
    ) -> Result<Self, Invalid> {
        let (_, settings) = Catalog::parse_markdown(kind, path, text)?;
        Ok(Self {
            source,
            settings,
            delivery: None,
        })
    }

    /// Opt into the native role names and their baseline permissions.
    /// No prompt text is supplied. The baseline permits broad tool use.
    /// Review overrides before starting a session with this preset.
    #[must_use]
    fn builtin_roles(native: Option<bool>, release: Release) -> Value {
        let rule = |action: &str, resource: &str, effect: &str| json!({"action":action,"resource":resource,"effect":effect});
        let sensitive = || {
            [
                rule("read", "*.env", "ask"),
                rule("read", "*.env.*", "ask"),
                rule("read", "*.env.example", "allow"),
            ]
        };
        let mut global = vec![rule("*", "*", "allow")];
        global.extend(sensitive());
        let mut general = vec![rule("question", "*", "deny")];
        if native.is_none() {
            general.push(rule("subagent", "*", "deny"));
        }
        let mut explore = vec![rule("*", "*", "deny")];
        explore.extend(
            ["shell", "grep", "glob", "webfetch", "websearch", "read"]
                .map(|action| rule(action, "*", "allow")),
        );
        explore.extend(sensitive());
        if matches!(release, Release::V2_7_0 | Release::Development) {
            explore.push(rule("execute", "*", "allow"));
        }
        explore.push(rule("subagent", "*", "deny"));
        explore.push(rule("external_directory", "*", "allow"));
        if release == Release::V2_6_7 && native == Some(true) {
            explore.push(rule("execute", "*", "allow"));
        }
        let internal = json!({"hidden":true,"permissions":[rule("*","*","deny")]});
        let mut roles = json!({
            "permissions":global,
            "agents":{
                "build":{"mode":"primary","permissions":[rule("question","*","allow")]},
                "general":{"mode":"subagent","permissions":general},
                "explore":{"mode":"subagent","permissions":explore},
                "compaction":{"hidden":true},"title":internal,"summary":internal,
                "plan":{"mode":"primary","permissions":[rule("question","*","allow"),rule("edit","*","deny"),rule("edit","~/.opencode/plan/*","allow")]}
            }
        });
        if native.is_some() {
            if matches!(release, Release::V2_7_0 | Release::Development)
                && let Some(list) = roles["agents"]["plan"]["permissions"].as_array_mut()
            {
                list.push(rule("opencode_api", "*", "deny"));
            }
            for name in [
                "Build",
                "General",
                "Explore",
                "Compaction",
                "Title",
                "Summary",
                "Plan",
            ] {
                let row = &mut roles["agents"][name.to_ascii_lowercase()];
                row["name"] = name.into();
                if row.get("mode").is_none() {
                    row["mode"] = "primary".into();
                }
            }
        }
        roles
    }

    /// Parse without expanding any references. Comments and trailing commas
    /// are supported. Duplicate fields are ambiguous and fail.
    ///
    /// # Errors
    /// Rejects malformed or oversized documents.
    pub fn parse(source: Source, text: &str) -> Result<Self, Invalid> {
        if text.len() as u64 > LIMIT {
            return Err(Invalid);
        }
        let settings = document::parse_json_value(text.trim_start_matches('\u{feff}'), false)
            .map_err(|_| Invalid)?;
        Ok(Self {
            source,
            settings,
            delivery: None,
        })
    }

    /// Inspect the private document before merging and policy extraction.
    #[must_use]
    pub fn document(&self) -> &Value {
        &self.settings
    }

    /// Tag a connected workspace with its verified integration and
    /// account. Managed policy can withhold settings independently of
    /// the delivered restrictions. Discard on logout.
    ///
    /// # Errors
    /// Rejects malformed identities and configuration documents.
    pub fn workspace(
        integration: &str,
        account: Option<&str>,
        text: &str,
    ) -> Result<Self, Invalid> {
        let mut layer = Self::parse(Source::Workspace, text)?;
        layer.delivery = Some(super::policy::integration_key(integration, account)?);
        Ok(layer)
    }

    /// Resolve values in this layer before merging. The host knows this
    /// document's origin and checks every variable name and file reference.
    /// Return `Ok(None)` for a missing value, or `Err(Invalid)` to refuse.
    /// Returned text is literal and never expanded a second time in this pass.
    ///
    /// # Errors
    /// Fails on refused, malformed or oversized substitutions.
    pub fn expand(
        mut self,
        resolve: impl FnMut(Reference<'_>) -> Result<Option<String>, Invalid>,
    ) -> Result<Self, Invalid> {
        variables::expand(&mut self.settings, false, resolve)?;
        Ok(self)
    }

    /// Single-pass `OpenCode` substitutions in decoded string values.
    /// Resolve explicit environment tokens inside file paths, then
    /// present the entire resulting path to the host. Check it against
    /// the original source directory and file policy. File contents are
    /// trimmed. No replacement is interpreted as syntax.
    ///
    /// # Errors
    /// Rejects malformed, refused or oversized lookups. The application
    /// decides whether missing values should fail or yield empty text.
    pub fn expand_opencode(
        mut self,
        resolve: impl FnMut(Reference<'_>) -> Result<Option<String>, Invalid>,
    ) -> Result<Self, Invalid> {
        variables::expand(&mut self.settings, true, resolve)?;
        Ok(self)
    }
}

#[derive(Clone, Copy)]
enum Preset<'a> {
    Empty,
    Builtin,
    OpenCode {
        release: Release,
        channel: &'a str,
        overrides: &'a str,
    },
}

impl Preset<'_> {
    fn release(self) -> Release {
        match self {
            Self::OpenCode { release, .. } => release,
            _ => Release::default(),
        }
    }
}

/// The effective private application settings and their separately ordered
/// administrative rules. Treat all fields as potentially sensitive.
pub struct Settings {
    resolved: Value,
    flags: flags::Flags,
    catalog: Catalog,
    policies: Policies,
    plugin_sources: Vec<Source>,
    reference_sources: BTreeMap<String, Source>,
}

impl Settings {
    /// Resolve from scratch. Settings prefer the nearest direct file, then
    /// hidden files, workspace, system and managed values. Policies prefer
    /// broader sources. A tie preserves the caller's input order.
    ///
    /// # Errors
    /// Refuses invalid definitions, statements and excess total bytes. No
    /// partially applied snapshot is returned.
    pub fn resolve(layers: impl IntoIterator<Item = Layer>) -> Result<Self, Invalid> {
        Self::build(layers, Preset::Empty)
    }

    /// Opt into built-in roles with nested delegation denied for General
    /// and no Code Mode grant for Explore. Includes
    /// broad access. Explicit global and agent rules can narrow it. No
    /// role supplies instructions or modifies the caller's prompts.
    ///
    /// # Errors
    /// Uses the same admission checks as `resolve`.
    pub fn with_builtin_roles(layers: impl IntoIterator<Item = Layer>) -> Result<Self, Invalid> {
        Self::build(layers, Preset::Builtin)
    }

    /// Opt into the `OpenCode` role order and baseline permissions, including
    /// delegation by General and the flag-dependent Explore execute grant.
    /// Supply the release channel and flag overrides explicitly. No role
    /// instructions or credentials are loaded. Review broad grants first.
    ///
    /// # Errors
    /// Uses the same admission checks as `resolve`.
    pub fn with_opencode_roles(
        layers: impl IntoIterator<Item = Layer>,
        channel: &str,
        overrides: &str,
    ) -> Result<Self, Invalid> {
        Self::with_opencode_roles_for(Release::V2_6_7, layers, channel, overrides)
    }

    /// Use the chosen release's ordered roles, permissions and flag
    /// precedence. The 2.7.0 preset allows Code Mode on Explore even
    /// without the full runtime and denies local API calls on Plan.
    ///
    /// # Errors
    /// Uses the same admission checks as [`Self::resolve`].
    pub fn with_opencode_roles_for(
        release: Release,
        layers: impl IntoIterator<Item = Layer>,
        channel: &str,
        overrides: &str,
    ) -> Result<Self, Invalid> {
        Self::build(
            layers,
            Preset::OpenCode {
                release,
                channel,
                overrides,
            },
        )
    }

    fn admitted(
        layers: impl IntoIterator<Item = Layer>,
        release: Release,
    ) -> Result<(Vec<Layer>, Policies, flags::Flags), Invalid> {
        let mut ordered = Vec::new();
        let mut remaining = LIMIT;
        for layer in layers {
            if ordered.len() >= 1024 {
                return Err(Invalid);
            }
            let size = serde_json::to_vec(&layer.settings)
                .map_err(|_| Invalid)?
                .len();
            remaining = remaining.checked_sub(size as u64).ok_or(Invalid)?;
            ordered.push(layer);
        }
        ordered.sort_by_key(|l| l.source);
        let mut policies = Policies::default();
        let mut flags = flags::Flags::new(release);
        for layer in &mut ordered {
            policies.collect(layer.source, &mut layer.settings)?;
        }
        policies.order();
        ordered.retain(|layer| {
            !layer
                .delivery
                .as_deref()
                .is_some_and(|name| policies.withhold(name))
        });
        for layer in &ordered {
            flags.apply(&layer.settings)?;
        }
        Ok((ordered, policies, flags))
    }

    fn build(layers: impl IntoIterator<Item = Layer>, preset: Preset<'_>) -> Result<Self, Invalid> {
        let release = preset.release();
        let (ordered, policies, flags) = Self::admitted(layers, release)?;
        let mut plugin_sources = Vec::new();
        let mut reference_sources = BTreeMap::new();
        let mut catalog = Catalog::default();
        let mut settings = json!({});
        if !matches!(preset, Preset::Empty) {
            let native = if let Preset::OpenCode {
                channel, overrides, ..
            } = preset
            {
                catalog.native_order();
                Some(flags.resolve(channel, overrides)["full_codemode"].enabled)
            } else {
                None
            };
            settings = Layer::builtin_roles(native, release);
            catalog.preset(&mut settings)?;
            catalog.layer(&settings)?;
        }
        for mut layer in ordered {
            catalog.layer(&layer.settings)?;
            if let Some(entries) = layer
                .settings
                .as_object_mut()
                .ok_or(Invalid)?
                .remove("references")
            {
                let Value::Object(entries) = entries else {
                    return Err(Invalid);
                };
                if settings.get("references").is_none() {
                    settings["references"] = json!({});
                }
                for (alias, entry) in entries {
                    settings["references"][&alias] = entry;
                    reference_sources.insert(alias, layer.source);
                }
            }
            for group in ["agents", "commands"] {
                if layer
                    .settings
                    .as_object_mut()
                    .ok_or(Invalid)?
                    .remove(group)
                    .is_some()
                {
                    settings[group] = json!({});
                }
            }
            for name in ["skills", "instructions", "plugins"] {
                let Some(list) = layer.settings.as_object_mut().ok_or(Invalid)?.remove(name) else {
                    continue;
                };
                let Value::Array(entries) = list else {
                    return Err(Invalid);
                };
                if name == "plugins" {
                    plugin_sources.extend(std::iter::repeat_n(layer.source, entries.len()));
                } else if name == "instructions" && entries.iter().any(|v| !v.is_string()) {
                    return Err(Invalid);
                }
                if settings.get(name).is_none() {
                    settings[name] = json!([]);
                }
                settings[name]
                    .as_array_mut()
                    .ok_or(Invalid)?
                    .extend(entries);
            }
            merge(&mut settings, &layer.settings);
        }
        catalog.project(&mut settings);
        Ok(Self {
            resolved: settings,
            flags,
            catalog,
            policies,
            plugin_sources,
            reference_sources,
        })
    }

    #[must_use]
    pub fn flags(&self) -> &flags::Flags {
        &self.flags
    }

    #[must_use]
    pub fn values(&self) -> &Value {
        &self.resolved
    }

    #[must_use]
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    #[must_use]
    pub fn policies(&self) -> &Policies {
        &self.policies
    }

    /// Original ordered plugin entries with host-assigned provenance.
    /// Resolve relative packages at their declaring configuration source.
    pub fn plugin_entries(&self) -> impl Iterator<Item = (Source, &Value)> {
        self.plugin_sources
            .iter()
            .copied()
            .zip(self.resolved["plugins"].as_array().into_iter().flatten())
    }

    pub(super) fn reference_entries(&self) -> impl Iterator<Item = (Source, &str, &Value)> {
        self.reference_sources
            .iter()
            .map(|(name, source)| (*source, name.as_str(), &self.resolved["references"][name]))
    }

    #[must_use]
    pub fn primary(&self) -> Option<&str> {
        self.catalog
            .primary(self.resolved["default_agent"].as_str())
    }
}
