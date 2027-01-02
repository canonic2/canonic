//! Project declarations for process secrets. Actual credentials and provider grants are host-owned.

use super::{Error, Recipe, model::Kind, pointer, variable_name};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub const DEVELOPMENT: &str = "development";

pub type Suggestions = BTreeMap<String, Suggestion>;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Suggestion {
    pub provider: ProviderSource,
    pub destinations: Vec<Destination>,
}

pub use canonic_connection_kit_providers::shared::ProviderSource;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub target: String,
    pub member: Option<String>,
    pub file: Option<String>,
    pub variable: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// Fixed execution environment for this target. An omitted value follows the run's selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub environment: Option<String>,
    /// Destination variable and source selector for a native target.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Destination variables and source selectors keyed by Compose service name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<String, BTreeMap<String, String>>,
    /// Native files keyed by the environment variable that receives the path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, File>,
    /// Files mounted for individual Compose services, keyed by the service and mount name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub member_files: BTreeMap<String, BTreeMap<String, File>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct File {
    /// An ignored checkout-relative path for native targets, or an absolute container path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub path: Option<String>,
    /// Keys and source selectors for a rendered dotenv file.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dotenv: BTreeMap<String, String>,
    /// Render just the bytes of the single named entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<BTreeMap<String, String>>,
}

impl File {
    #[must_use]
    pub fn inputs(&self) -> &BTreeMap<String, String> {
        self.raw.as_ref().unwrap_or(&self.dotenv)
    }
}

#[derive(Clone, Copy)]
pub enum Source<'a> {
    Dotenv(&'a str),
    WorkspaceDotenv,
    Grant(&'a str),
}

impl<'a> Source<'a> {
    #[must_use]
    pub fn parse(value: &'a str) -> Option<Self> {
        match value {
            "dotenv" => Some(Self::Dotenv(".env")),
            "workspace-dotenv" => Some(Self::WorkspaceDotenv),
            _ => match value.split_once(':')? {
                ("dotenv", path) if valid_relative_path(path, &[]) => Some(Self::Dotenv(path)),
                ("grant", id) if identifier(id) => Some(Self::Grant(id)),
                _ => None,
            },
        }
    }
}

fn valid_relative_path(path: &str, extra_reserved: &[&str]) -> bool {
    path.len() <= 512
        && path.split('/').all(|part| {
            !part.is_empty()
                && !matches!(part, "." | ".." | ".git" | ".gate")
                && !extra_reserved.contains(&part)
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        })
}

#[must_use]
pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && value.as_bytes()[0].is_ascii_alphanumeric()
}

impl Target {
    pub fn inputs(&self) -> impl Iterator<Item = (Option<&str>, &str, &str)> {
        self.env
            .iter()
            .map(|(key, source)| (None, key.as_str(), source.as_str()))
            .chain(self.members.iter().flat_map(|(member, env)| {
                env.iter().map(move |(key, source)| {
                    (Some(member.as_str()), key.as_str(), source.as_str())
                })
            }))
    }

    pub fn files(&self) -> impl Iterator<Item = (Option<&str>, &str, &File)> {
        self.files
            .iter()
            .map(|(name, file)| (None, name.as_str(), file))
            .chain(self.member_files.iter().flat_map(|(member, files)| {
                files
                    .iter()
                    .map(move |(name, file)| (Some(member.as_str()), name.as_str(), file))
            }))
    }

    #[must_use]
    pub fn has_inputs(&self) -> bool {
        self.inputs().next().is_some() || self.files().next().is_some()
    }
}

pub(super) fn validate(recipe: &Recipe) -> Result<(), (String, String)> {
    for (name, target) in &recipe.secrets {
        let field = format!("/secrets/{}", pointer(name));
        let compose = recipe
            .services
            .get(name)
            .is_some_and(|s| s.kind == Kind::Compose);
        let native = recipe
            .services
            .get(name)
            .is_some_and(|s| s.kind == Kind::Process)
            || recipe
                .commands
                .get(name)
                .is_some_and(|c| c.compose.is_none());
        let valid_native_inputs =
            native || (compose && target.env.is_empty() && target.files.is_empty());
        let valid_member_inputs =
            compose || (target.members.is_empty() && target.member_files.is_empty());
        if !(valid_native_inputs && valid_member_inputs) {
            return Err((
                field,
                "use env for a native target or members for a Compose group".into(),
            ));
        }
        validate_files(target, &field)?;
        if target
            .environment
            .as_deref()
            .is_some_and(|name| !identifier(name))
        {
            return Err((
                format!("{field}/environment"),
                "invalid environment name".into(),
            ));
        }
        if target.inputs().take(65).count() > 64
            || target
                .members
                .iter()
                .any(|(name, map)| !identifier(name) || map.is_empty())
        {
            return Err((
                field,
                "expected valid Compose members and at most 64 secret inputs per target".into(),
            ));
        }
        for (member, name, source) in target.inputs() {
            if !variable_name(name)
                || name.len() > 128
                || name.starts_with("HUB_")
                || matches!(name, "TMPDIR" | "TMP" | "TEMP")
                || (compose && (name.starts_with("DOCKER_") || name.starts_with("COMPOSE_")))
            {
                let key = member.map_or_else(
                    || format!("{field}/env"),
                    |member| format!("{field}/members/{member}"),
                );
                return Err((
                    format!("{key}/{}", pointer(name)),
                    "invalid or reserved secret destination".into(),
                ));
            }
            if Source::parse(source).is_none() {
                return Err((
                    field,
                    "expected dotenv, dotenv:PROJECT_RELATIVE_PATH, workspace-dotenv, or grant:NAME".into(),
                ));
            }
        }
    }
    for (name, env) in &recipe.secret_shells {
        if !identifier(name)
            || env.is_empty()
            || env.len() > 64
            || env
                .iter()
                .any(|(key, value)| !usable_env(key) || Source::parse(value).is_none())
        {
            return Err((
                format!("/secret_shells/{}", pointer(name)),
                "expected a named profile with 1 to 64 secret environment bindings".into(),
            ));
        }
    }
    validate_suggestions(&recipe.secret_grants)
}

fn validate_suggestions(suggestions: &Suggestions) -> Result<(), (String, String)> {
    if suggestions.len() > 512 {
        return Err((
            "/secret_grants".into(),
            "expected at most 512 suggestions".into(),
        ));
    }
    for (name, suggestion) in suggestions {
        let field = format!("/secret_grants/{}", pointer(name));
        if !identifier(name) {
            return Err((field, "invalid grant name".into()));
        }
        if !suggestion.provider.is_valid() {
            return Err((
                format!("{field}/provider"),
                "invalid shared credential reference".into(),
            ));
        }
        let destinations = &suggestion.destinations;
        if !(1..=512).contains(&destinations.len())
            || destinations.iter().collect::<BTreeSet<_>>().len() != destinations.len()
        {
            return Err((
                format!("{field}/destinations"),
                "expected 1 to 512 unique destinations".into(),
            ));
        }
        for (index, destination) in destinations.iter().enumerate() {
            if !identifier(
                destination
                    .target
                    .strip_prefix("shell:")
                    .unwrap_or(&destination.target),
            ) || destination
                .member
                .as_deref()
                .is_some_and(|member| !identifier(member))
                || destination
                    .file
                    .as_deref()
                    .is_some_and(|file| !identifier(file))
                || !variable_name(&destination.variable)
                || destination.variable.len() > 128
            {
                return Err((
                    format!("{field}/destinations/{index}"),
                    "invalid target, member, file or variable".into(),
                ));
            }
        }
    }
    Ok(())
}

fn usable_env(name: &str) -> bool {
    variable_name(name)
        && name.len() <= 128
        && !name.starts_with("HUB_")
        && !matches!(name, "TMPDIR" | "TMP" | "TEMP")
}

fn validate_files(target: &Target, field: &str) -> Result<(), (String, String)> {
    let mut destinations: BTreeSet<(Option<&str>, String)> = BTreeSet::new();
    let mut count = target.inputs().count();
    for (member, name, file) in target.files() {
        let field = format!("{field}/files/{}", pointer(name));
        let valid_name = member.map_or_else(
            || usable_env(name) && !target.env.contains_key(name),
            |member| identifier(member) && identifier(name),
        );
        let path = file
            .path
            .clone()
            .or_else(|| member.map(|_| format!("/run/secrets/{name}")));
        let valid_path = path.as_deref().is_none_or(|path| {
            let relative = if member.is_some() {
                path.strip_prefix('/')
            } else {
                Some(path)
            };
            relative.is_some_and(|path| valid_relative_path(path, &[".hub"]))
                && !destinations.iter().any(|(owner, other)| {
                    *owner == member
                        && (std::path::Path::new(path).starts_with(other)
                            || std::path::Path::new(other).starts_with(path))
                })
                && destinations.insert((member, path.to_owned()))
        });
        let valid_format = file.raw.as_ref().map_or(!file.dotenv.is_empty(), |raw| {
            file.dotenv.is_empty() && raw.len() == 1
        });
        count += file.inputs().len();
        if !valid_name
            || !valid_path
            || !valid_format
            || count > 64
            || file.inputs().iter().any(|(key, source)| {
                !variable_name(key) || key.len() > 128 || Source::parse(source).is_none()
            })
        {
            return Err((field, "expected a unique confined path, valid name and a dotenv map or one raw entry within the 64-input limit".into()));
        }
    }
    Ok(())
}

pub(super) fn check_overlay(base: &Value, overlay: &Value) -> Result<(), Error> {
    if overlay.get("secret_grants").is_some() {
        return Err(Error::new(
            "hub.local.yml",
            "/secret_grants",
            "grant suggestions belong in hub.yml",
        ));
    }
    if let Some(profiles) = overlay["secret_shells"].as_object() {
        for (name, values) in profiles {
            check_inputs(&base["secret_shells"][name], values, "/secret_shells")?;
        }
    }
    let Some(overrides) = overlay["secrets"].as_object() else {
        return Ok(());
    };
    for (name, target) in overrides {
        let field = format!("/secrets/{}", pointer(name));
        let declared = &base["secrets"][name];
        if target.get("environment").is_some()
            || declared["environment"]
                .as_str()
                .is_some_and(|environment| environment != DEVELOPMENT)
        {
            return Err(Error::new(
                "hub.local.yml",
                &field,
                "environment selection and protected secret bindings belong in hub.yml",
            ));
        }
        let Some(entries) = target.as_object() else {
            continue;
        };
        for (section, value) in entries {
            if section == "env" {
                check_inputs(&declared[section], value, &format!("{field}/env"))?;
            } else if section == "members"
                && let Some(members) = value.as_object()
            {
                for (member, inputs) in members {
                    check_inputs(
                        &declared[section][member],
                        inputs,
                        &format!("{field}/members/{}", pointer(member)),
                    )?;
                }
            } else if section == "files" {
                check_file_sources(&declared[section], value, &field)?;
            } else if section == "member_files" {
                for (member, files) in value.as_object().into_iter().flatten() {
                    check_file_sources(&declared[section][member], files, &field)?;
                }
            }
        }
    }
    Ok(())
}

fn check_file_sources(base: &Value, overlay: &Value, field: &str) -> Result<(), Error> {
    for (name, file) in overlay.as_object().into_iter().flatten() {
        let expected = &base[name];
        if expected.is_null() || !file.is_object() {
            return Err(Error::new(
                "hub.local.yml",
                field,
                "only source bindings of declared files can be overridden",
            ));
        }
        for (format, inputs) in file.as_object().into_iter().flatten() {
            if !matches!(format.as_str(), "dotenv" | "raw")
                || !expected[format].is_object()
                || !inputs.is_object()
            {
                return Err(Error::new(
                    "hub.local.yml",
                    field,
                    "file location and format belong in hub.yml",
                ));
            }
            check_inputs(&expected[format], inputs, field)?;
        }
    }
    Ok(())
}

fn check_inputs(base: &Value, overlay: &Value, field: &str) -> Result<(), Error> {
    for (name, _) in overlay.as_object().into_iter().flatten() {
        if base.get(name).is_none() {
            return Err(Error::new(
                "hub.local.yml",
                field,
                "only sources of declared inputs can be overridden",
            ));
        }
    }
    Ok(())
}

pub fn environment<'a>(recipe: &'a Recipe, names: &[String]) -> Result<&'a str, &'static str> {
    let fixed: BTreeSet<_> = names
        .iter()
        .filter_map(|name| recipe.secrets.get(name)?.environment.as_deref())
        .collect();
    if fixed.len() > 1 {
        return Err("selected targets require different secret environments");
    }
    Ok(fixed.first().copied().unwrap_or(DEVELOPMENT))
}

#[must_use]
pub fn sync_file<'a>(recipe: &'a Recipe, target: &str, file: &str) -> Option<&'a File> {
    let target = recipe.secrets.get(target)?;
    if target.environment.as_deref().unwrap_or(DEVELOPMENT) != DEVELOPMENT {
        return None;
    }
    target.files.get(file).filter(|file| file.path.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Configuration;

    #[test]
    fn suggestions_accept_sources_and_destinations_but_reject_authentication_and_local_overrides() {
        let base = "version: 2\nsecret_grants:\n  token:\n    provider: {kind: doppler, project: app, config: dev, key: TOKEN}\n    destinations: [{target: api, variable: TOKEN}]\n";
        let parse =
            |base: &str, local: Option<&str>| Configuration::parse(base, local, &BTreeMap::new());
        assert_eq!(
            parse(base, None).unwrap().recipe.secret_grants["token"].destinations[0].target,
            "api"
        );
        let with_link = |selector: &str| {
            base.replace(
                "kind: doppler, project: app, config: dev, key: TOKEN",
                selector,
            )
        };
        for link in [
            "kind: 1password, reference: 'op://team/service/password'",
            "kind: vault, mount: kv, path: team/service, field: password",
            "kind: bitwarden, item: item-id, field: password",
        ] {
            assert!(parse(&with_link(link), None).is_ok(), "{link}");
        }
        for link in [
            "kind: 1password, reference: 'op://team/service/password', executable: /bin/op",
            "kind: vault, mount: kv, path: team/../service, field: password",
            "kind: doppler, project: app, config: dev, key: TOKEN, token: password",
        ] {
            assert!(parse(&with_link(link), None).is_err());
        }
        let auth = base.replace("key: TOKEN", "key: TOKEN, auth: {kind: cli_login}");
        assert!(parse(&auth, None).is_err());
        assert!(parse(base, Some("version: 2\nsecret_grants: {}\n")).is_err());
        let duplicate = base.replace(
            "variable: TOKEN}]",
            "variable: TOKEN}, {target: api, variable: TOKEN}]",
        );
        assert!(parse(&duplicate, None).is_err());
    }

    #[test]
    fn project_dotenv_selectors_require_a_confined_relative_path() {
        assert!(matches!(
            Source::parse("dotenv:.hub/local/stack.env"),
            Some(Source::Dotenv(".hub/local/stack.env"))
        ));
        for invalid in [
            "dotenv:",
            "dotenv:/tmp/key",
            "dotenv:../key",
            "dotenv:.git/config",
            "dotenv:a//b",
        ] {
            assert!(Source::parse(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn development_overlay_can_change_a_file_source_with_its_destination_pinned() {
        let base = "version: 2\ncommands: {app: {command: ['/bin/sh']}}\nsecrets:\n  app:\n    files:\n      APP_ENV:\n        path: .env\n        dotenv: {KEY: dotenv}\n";
        let parse = |local| Configuration::parse(base, Some(local), &BTreeMap::new());
        let local = parse("version: 2\nsecrets:\n  app:\n    files:\n      APP_ENV:\n        dotenv: {KEY: 'grant:team'}\n").unwrap();
        let file = &local.recipe.secrets["app"].files["APP_ENV"];
        assert_eq!(file.path.as_deref(), Some(".env"));
        assert_eq!(file.dotenv["KEY"], "grant:team");
        assert!(
            parse("version: 2\nsecrets:\n  app:\n    files:\n      APP_ENV: {path: other}\n")
                .is_err()
        );
    }

    const BASE: &str = "version: 2\ncommands:\n  fast: {command: [true]}\n  billing: {command: [true]}\nsecrets:\n  fast:\n    env: {KEY: dotenv}\n  billing:\n    environment: sandbox\n    env: {KEY: 'grant:sandbox'}\n";

    #[test]
    fn local_file_can_change_only_the_source_of_a_declared_development_input() {
        let base = BASE.replace("[true]", "['true']");
        let parse = |local| Configuration::parse(&base, Some(local), &BTreeMap::new());
        let local =
            parse("version: 2\nsecrets:\n  fast:\n    env: {KEY: workspace-dotenv}\n").unwrap();
        assert_eq!(local.recipe.secrets["fast"].env["KEY"], "workspace-dotenv");
        assert!(parse("version: 2\nsecrets:\n  billing:\n    env: {KEY: dotenv}\n").is_err());
        assert!(parse("version: 2\nsecrets:\n  fast:\n    env: {OTHER: dotenv}\n").is_err());
    }
}
