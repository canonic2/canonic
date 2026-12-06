//! Resolves selected, consumer-scoped inputs before launch effects.

pub(crate) mod approvals;
pub(crate) mod dotenv;
mod files;
mod providers;
mod snapshot;

use crate::checkout::git::process::Git;
use crate::features::configuration::{
    self,
    secrets::{DEVELOPMENT, Destination as GrantDestination, Source, Suggestions, Target},
};
use crate::integrations::mcp_auth::{Home, Overrides};
use crate::workspaces::model::{Error, Result};
#[cfg(unix)]
use crate::workspaces::{model::Binding, storage};
pub(crate) use dotenv::ignored as ignored_project_path;
pub(crate) use providers::{
    ADAPTERS as PROVIDER_PLUGINS, Adapter as ProviderPlugin, adapter as provider_plugin,
};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
pub(crate) use snapshot::Pending;
pub(crate) use snapshot::Snapshot;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};
use zeroize::Zeroizing;

const CONFIG_LIMIT: usize = 1024 * 1024;
const SETTINGS_PATH: &str = "~/.hub/process-secrets.yml";

pub(crate) fn check_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(Error::new(
            "secret_provider_timeout",
            "secret resolution exceeded its deadline",
        ));
    }
    Ok(())
}

/// The registered project root and its durable registration ID.
pub(crate) type ProjectScope<'a> = (&'a Path, &'a str);

pub(crate) fn sync_file(
    project: ProjectScope<'_>,
    checkout: &crate::workspaces::model::Binding,
    target: &str,
    name: &str,
) -> Result<serde_json::Value> {
    let config = configuration::load_at(&checkout.path, None, &BTreeMap::new())
        .map_err(|error| Error::new("secret_configuration", error.to_string()))?;
    let file =
        configuration::secrets::sync_file(&config.recipe, target, name).ok_or_else(|| {
            Error::new(
                "secret_file_destination",
                "sync requires a declared development file with an explicit checkout path",
            )
        })?;
    sync_declared_file(
        project,
        checkout,
        target,
        name,
        file,
        &config.recipe.secret_grants,
        &|| Ok(()),
    )
}

pub(crate) fn sync_declared_file(
    project: ProjectScope<'_>,
    checkout: &crate::workspaces::model::Binding,
    target: &str,
    name: &str,
    file: &configuration::secrets::File,
    suggestions: &Suggestions,
    check: &impl Fn() -> Result<()>,
) -> Result<serde_json::Value> {
    let path = file.path.as_deref().ok_or_else(|| {
        Error::new(
            "secret_file_destination",
            "sync requires an explicit checkout path",
        )
    })?;
    let selection = Target {
        files: BTreeMap::from([(name.into(), file.clone())]),
        ..Target::default()
    };
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    let prepared = Resolver::new(project, &checkout.path, DEVELOPMENT, None, suggestions).resolve(
        target,
        &selection,
        &|| {
            check_deadline(deadline)?;
            check()
        },
        deadline,
    )?;
    let rendered = &prepared.values.files[0];
    let home = Home::locate(&Overrides::from_environment())
        .map_err(|_| Error::new("secret_delivery", "cannot locate private Hub state"))?;
    let directory = home.dir().join("state/process-secret-sync");
    home.private_dir(&directory)
        .map_err(|_| Error::new("secret_delivery", "cannot prepare private sync state"))?;
    check()?;
    files::sync(checkout, path, rendered.content.as_bytes(), &directory)?;
    Ok(serde_json::json!({"path":path,"secret_sources":prepared.sources}))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resolved {
    pub(crate) native: BTreeMap<String, String>,
    pub(crate) members: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) files: Vec<RenderedFile>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenderedFile {
    pub(crate) member: Option<String>,
    pub(crate) name: String,
    pub(crate) path: Option<String>,
    pub(crate) content: String,
}

impl Drop for RenderedFile {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.content.zeroize();
    }
}

pub(crate) struct Prepared {
    pub(crate) values: Resolved,
    pub(crate) sources: BTreeMap<String, String>,
    #[cfg(unix)]
    pub(crate) authority: String,
    #[cfg(unix)]
    approved_revision: Option<String>,
}

#[cfg(unix)]
impl Prepared {
    /// Launch input already obtained from its owning tool.
    pub(crate) fn launch_input(authority: &str) -> Self {
        Self {
            values: Resolved {
                native: BTreeMap::new(),
                members: BTreeMap::new(),
                files: Vec::new(),
            },
            sources: BTreeMap::new(),
            authority: authority.into(),
            approved_revision: None,
        }
    }
}

impl Drop for Resolved {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for value in self
            .native
            .values_mut()
            .chain(self.members.values_mut().flat_map(BTreeMap::values_mut))
        {
            value.zeroize();
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u8,
    grants: BTreeMap<String, Grant>,
}

impl Settings {
    fn grant(
        &self,
        name: &str,
        project: &Path,
        environment: &str,
        destination: &GrantDestination,
    ) -> Result<&Grant> {
        let grant = self
            .grants
            .get(name)
            .ok_or_else(|| settings_error(format!("grant {name} is missing")))?;
        let mismatch = if grant.project != project {
            Some("project")
        } else if grant.environment != environment {
            Some("environment")
        } else if !grant.allows(destination) {
            Some(if grant.destinations.is_some() {
                "destinations"
            } else {
                "target, member, file or variable"
            })
        } else {
            None
        };
        if let Some(field) = mismatch {
            return Err(settings_error(format!(
                "the {field} in grant {name} does not match the selected consumer"
            )));
        }
        Ok(grant)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    project: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    member: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    variable: Option<String>,
    environment: String,
    checkout: Option<PathBuf>,
    revision: Option<String>,
    provider: providers::Provider,
    #[serde(
        default,
        deserialize_with = "grant_destinations",
        skip_serializing_if = "Option::is_none"
    )]
    destinations: Option<BTreeSet<GrantDestination>>,
}

fn grant_destinations<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<BTreeSet<GrantDestination>>, D::Error> {
    let Some(destinations) = Option::<Vec<GrantDestination>>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let count = destinations.len();
    let unique: BTreeSet<_> = destinations.into_iter().collect();
    if unique.len() != count {
        return Err(serde::de::Error::custom("duplicate grant destination"));
    }
    Ok(Some(unique))
}

#[cfg(test)]
#[test]
fn duplicate_grant_destinations_are_rejected() {
    let yaml = "
project: /path/to/acme
environment: development
provider: {kind: keychain, entry: test}
destinations:
  - {target: api, variable: TOKEN}
  - {target: api, variable: TOKEN}
";
    assert!(serde_saphyr::from_str::<Grant>(yaml).is_err());
}

impl Grant {
    fn destination_error(&self) -> Option<&'static str> {
        match &self.destinations {
            None if self.target.is_none() => Some("target is required for a single destination"),
            None if self.variable.is_none() => {
                Some("variable is required for a single destination")
            }
            Some(destinations) if destinations.is_empty() || destinations.len() > 512 => {
                Some("destinations must contain 1 to 512 entries")
            }
            Some(_)
                if self.target.is_some()
                    || self.member.is_some()
                    || self.file.is_some()
                    || self.variable.is_some() =>
            {
                Some(
                    "destinations requires removing the top-level target, member, file and variable fields",
                )
            }
            _ => None,
        }
    }

    fn allows(&self, destination: &GrantDestination) -> bool {
        match &self.destinations {
            None => {
                self.target.as_ref() == Some(&destination.target)
                    && self.member == destination.member
                    && self.file == destination.file
                    && self.variable.as_ref() == Some(&destination.variable)
            }
            Some(destinations) => destinations.contains(destination),
        }
    }
}

pub(crate) struct Resolver<'a> {
    project: PathBuf,
    project_id: String,
    checkout: PathBuf,
    environment: String,
    settings: Option<Settings>,
    suggestions: &'a Suggestions,
    approved_revision: Option<String>,
    dotenv: BTreeMap<PathBuf, BTreeMap<String, String>>,
}

impl<'a> Resolver<'a> {
    pub(crate) fn new(
        (project, project_id): ProjectScope<'_>,
        checkout: &Path,
        environment: &str,
        approved_revision: Option<String>,
        suggestions: &'a Suggestions,
    ) -> Self {
        Self {
            project: project.into(),
            project_id: project_id.into(),
            checkout: checkout.into(),
            environment: environment.into(),
            settings: None,
            suggestions,
            approved_revision,
            dotenv: BTreeMap::new(),
        }
    }

    pub(crate) fn resolve(
        &mut self,
        target: &str,
        spec: &Target,
        check: &impl Fn() -> Result<()>,
        deadline: Instant,
    ) -> Result<Prepared> {
        let mut values = Resolved {
            native: BTreeMap::new(),
            members: BTreeMap::new(),
            files: Vec::new(),
        };
        let mut sources = BTreeMap::new();
        let mut grants = Vec::new();
        for (member, key, source) in spec.inputs() {
            check()?;
            let destination =
                member.map_or_else(|| key.to_owned(), |member| format!("{member}/{key}"));
            let (value, provenance, grant) = self
                .input(target, member, key, source, deadline, None)
                .map_err(|mut error| {
                    error.message = format!(
                        "{target}/{destination} ({}) from {source}: {}",
                        self.environment, error.message
                    );
                    error
                })?;
            if value.len() > providers::VALUE_LIMIT || value.contains('\0') {
                return Err(Error::new(
                    "secret_input_limit",
                    format!(
                        "{target}/{destination}: secret input exceeds its size or encoding limit"
                    ),
                ));
            }
            match member {
                Some(member) => values
                    .members
                    .entry(member.into())
                    .or_default()
                    .insert(key.into(), value),
                None => values.native.insert(key.into(), value),
            };
            sources.insert(destination, provenance);
            grants.extend(grant);
        }
        for (member, name, file) in spec.files() {
            let mut content = Zeroizing::new(String::new());
            for (key, source) in file.inputs() {
                check()?;
                let prefix = member.map_or_else(
                    || format!("file/{name}"),
                    |member| format!("{member}/file/{name}"),
                );
                let destination = format!("{prefix}/{key}");
                let (value, provenance, grant) = self
                    .input(target, member, key, source, deadline, Some(name))
                    .map_err(|mut error| {
                        error.message = format!("{target}/{destination}: {}", error.message);
                        error
                    })?;
                let value = Zeroizing::new(value);
                if value.len() > providers::VALUE_LIMIT || value.contains('\0') {
                    return Err(Error::new(
                        "secret_input_limit",
                        format!(
                            "{target}/{destination}: file input exceeds the size or encoding limit"
                        ),
                    ));
                }
                if file.raw.is_some() {
                    content.push_str(&value);
                } else {
                    dotenv::assignment(&mut content, key, &value);
                }
                sources.insert(destination, provenance);
                grants.extend(grant);
            }
            values.files.push(RenderedFile {
                member: member.map(str::to_owned),
                name: name.into(),
                path: file.path.clone(),
                content: std::mem::take(&mut *content),
            });
        }
        check()?;
        #[cfg(unix)]
        let authority = super::process::digest(&(&self.environment, &sources, grants))?;
        Ok(Prepared {
            values,
            sources,
            #[cfg(unix)]
            authority,
            #[cfg(unix)]
            approved_revision: self.approved_revision.clone(),
        })
    }

    fn input(
        &mut self,
        target: &str,
        member: Option<&str>,
        key: &str,
        selector: &str,
        deadline: Instant,
        file: Option<&str>,
    ) -> Result<(String, String, Option<String>)> {
        match Source::parse(selector).expect("validated source selector") {
            Source::Dotenv(_) | Source::WorkspaceDotenv if self.environment != DEVELOPMENT => {
                Err(Error::new(
                    "secret_source",
                    "this environment requires a host-approved provider grant",
                ))
            }
            Source::Dotenv(path) => Ok((
                dotenv::value(&mut self.dotenv, &self.project, path, key)?,
                selector.into(),
                None,
            )),
            Source::WorkspaceDotenv => Ok((
                dotenv::value(&mut self.dotenv, &self.checkout, ".env", key)?,
                selector.into(),
                None,
            )),
            Source::Grant(name) => {
                let destination = GrantDestination {
                    target: target.into(),
                    member: member.map(str::to_owned),
                    file: file.map(str::to_owned),
                    variable: key.into(),
                };
                let approved;
                let grant = if self.environment == DEVELOPMENT
                    && let Some(suggestion) = self.suggestions.get(name)
                {
                    approved = approvals::admit(
                        &self.project,
                        &self.project_id,
                        name,
                        suggestion,
                        &destination,
                    )?;
                    &approved
                } else {
                    if self.settings.is_none() {
                        self.settings = Some(load_settings()?.ok_or_else(missing_settings)?);
                    }
                    self.settings.as_ref().expect("loaded settings").grant(
                        name,
                        &self.project,
                        &self.environment,
                        &destination,
                    )?
                };
                authorize(grant, &self.checkout, self.approved_revision.as_deref())?;
                let value = grant.provider.resolve(deadline)?;
                Ok((
                    value,
                    format!("{}:{name}", grant.provider.name()),
                    Some(super::process::digest(grant)?),
                ))
            }
        }
    }
}

impl Drop for Resolver<'_> {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for value in self.dotenv.values_mut().flat_map(BTreeMap::values_mut) {
            value.zeroize();
        }
    }
}

#[cfg(unix)]
pub(crate) fn preflight(
    config: &configuration::Configuration,
    environment: &str,
    checkout: &Path,
) -> Result<Option<String>> {
    if environment == DEVELOPMENT {
        return Ok(None);
    }
    let refused = || {
        Error::new(
            "secret_protected",
            "protected execution requires committed project configuration without local or invocation overrides",
        )
    };
    let [source] = config.inputs.as_slice() else {
        return Err(refused());
    };
    let location = config
        .location
        .as_ref()
        .filter(|location| !location.explicit)
        .ok_or_else(refused)?;
    if !configuration::location::DEFAULTS.contains(&location.base_label.as_str())
        || config
            .provenance
            .values()
            .any(|source| source == "invocation")
    {
        return Err(refused());
    }
    let git = Git::installed().map_err(|_| refused())?;
    let revision = clean_revision(&git, checkout).ok_or_else(rejected_revision)?;
    let bytes = git
        .run(
            checkout,
            &["show", &format!("{revision}:{}", location.base_label)],
        )
        .map_err(|_| refused())?;
    if crate::interface::hash::digest(&bytes) != source.sha256 {
        return Err(refused());
    }
    Ok(Some(revision))
}

/// A protected launch uses the account's paths or checked-in project settings.
/// The requesting shell cannot change executable search or redirect tool setup.
#[cfg(unix)]
pub(crate) fn protected_environment() -> Result<BTreeMap<String, String>> {
    let home = crate::integrations::mcp_auth::account_home()
        .ok()
        .and_then(|path| path.into_os_string().into_string().ok())
        .ok_or_else(|| {
            Error::new(
                "secret_protected",
                "could not locate this account's home directory",
            )
        })?;
    Ok(BTreeMap::from([
        ("HOME".into(), home),
        (
            "PATH".into(),
            "/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin:/opt/homebrew/bin".into(),
        ),
    ]))
}

#[cfg(unix)]
pub(crate) fn check_destinations(
    service: &super::process::model::Service,
    target: &str,
    declaration: &Target,
) -> Result<()> {
    for (member, key, _) in declaration.inputs() {
        let collision = if let Some(member) = member {
            service
                .compose
                .as_ref()
                .and_then(|compose| compose.member_has_env(member, key))
                .ok_or_else(|| {
                    Error::new(
                        "secret_consumer",
                        format!("{target}/{member}: no selected Compose service"),
                    )
                })?
        } else {
            service.command.environment.contains_key(key)
        };
        if collision {
            return Err(Error::new(
                "secret_destination",
                format!(
                    "{target}/{}: destination already has an environment value",
                    member.map_or_else(|| key.to_owned(), |member| format!("{member}/{key}"))
                ),
            ));
        }
    }
    for (member, key, file) in declaration.files() {
        if let Some(member) = member {
            service
                .compose
                .as_ref()
                .ok_or_else(|| Error::new("secret_consumer", "Compose model is missing"))?
                .check_managed_file(member, &compose_file_path(key, file.path.as_deref()))?;
        } else if service.command.environment.contains_key(key) {
            return Err(Error::new(
                "secret_destination",
                format!("{target}/{key}: file path variable already exists"),
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn compose_file_path(name: &str, path: Option<&str>) -> String {
    path.map_or_else(|| format!("/run/secrets/{name}"), str::to_owned)
}

#[cfg(unix)]
pub(crate) fn check_checkout_files(
    checkout: &crate::workspaces::model::Binding,
    declaration: &Target,
) -> Result<()> {
    for path in declaration
        .files
        .values()
        .filter_map(|file| file.path.as_deref())
    {
        files::vacant(checkout, path)?;
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn check_compose_file(
    model: &serde_json::Value,
    member: &str,
    target: &str,
) -> Result<()> {
    let service = model["services"].get(member).ok_or_else(|| {
        Error::new(
            "secret_consumer",
            format!("{member}: no selected Compose service"),
        )
    })?;
    let overlaps = |path: &Path| Path::new(target).starts_with(path) || path.starts_with(target);
    let collision = [("secrets", "/run/secrets"), ("configs", "/")]
        .into_iter()
        .any(|(kind, directory)| {
            service[kind].as_array().into_iter().flatten().any(|mount| {
                mount
                    .as_str()
                    .or_else(|| mount["target"].as_str())
                    .or_else(|| mount["source"].as_str())
                    .is_some_and(|path| overlaps(&Path::new(directory).join(path)))
            })
        })
        || service["volumes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|mount| {
                mount["target"]
                    .as_str()
                    .is_some_and(|path| overlaps(Path::new(path)))
            })
        || super::compose::tmpfs::service_mounts(service)
            .any(|(target, _)| overlaps(Path::new(target)));
    if collision {
        return Err(Error::new(
            "secret_file_conflict",
            "managed Compose file conflicts with an existing mount",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn check_environment_size(
    service: &super::process::model::Service,
    values: &Resolved,
) -> Result<()> {
    if !values.native.is_empty()
        && service
            .command
            .environment
            .iter()
            .chain(&values.native)
            .map(|(key, value)| key.len() + value.len() + 2)
            .sum::<usize>()
            > 128 * 1024
    {
        return Err(Error::new(
            "secret_input_limit",
            "native environment with managed inputs exceeds 128 KiB",
        ));
    }
    Ok(())
}

fn authorize(grant: &Grant, checkout: &Path, approved_revision: Option<&str>) -> Result<()> {
    if grant.environment == DEVELOPMENT {
        return Ok(());
    }
    if approved_revision.is_none()
        || grant.revision.as_deref() != approved_revision
        || grant.checkout.as_deref() != Some(checkout)
    {
        return Err(rejected_revision());
    }
    Ok(())
}

fn rejected_revision() -> Error {
    Error::new(
        "secret_grant",
        "protected grant requires its approved checkout and clean Git revision",
    )
}

#[cfg(unix)]
fn clean_revision(git: &Git, checkout: &Path) -> Option<String> {
    if git
        .text(checkout, &["rev-parse", "--show-toplevel"])
        .ok()
        .as_deref()
        != checkout.to_str()
        || !git
            .run(
                checkout,
                &[
                    "-c",
                    "core.fsmonitor=false",
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
            )
            .is_ok_and(|changes| changes.is_empty())
    {
        return None;
    }
    git.text(checkout, &["rev-parse", "--verify", "HEAD"])
        .ok()
        .filter(|revision| {
            matches!(revision.len(), 40 | 64)
                && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

#[cfg(unix)]
fn verify_delivery_revision(checkout: &Binding, revision: &str) -> Result<()> {
    let git = Git::installed().map_err(|_| rejected_revision())?;
    storage::verify(checkout).map_err(|_| rejected_revision())?;
    if clean_revision(&git, &checkout.path).as_deref() != Some(revision) {
        return Err(rejected_revision());
    }
    Ok(())
}

pub(crate) fn inspect_settings() -> serde_json::Value {
    match load_settings() {
        Ok(Some(settings)) => settings_report(&settings),
        Ok(None) => {
            serde_json::json!({"ok":true,"state":"missing","message":missing_settings().message})
        }
        Err(error) => {
            serde_json::json!({"ok":false,"state":"invalid","code":error.code,"message":error.message})
        }
    }
}

pub(crate) fn check_settings() -> Result<serde_json::Value> {
    Ok(settings_report(
        &load_settings()?.ok_or_else(missing_settings)?,
    ))
}

fn settings_report(settings: &Settings) -> serde_json::Value {
    serde_json::json!({"ok":true,"state":"valid","grants":settings.grants.len(),"message":format!("{SETTINGS_PATH} is valid")})
}

fn settings_error(message: impl std::fmt::Display) -> Error {
    Error::new("secret_grant", format!("{SETTINGS_PATH}: {message}"))
}

fn missing_settings() -> Error {
    Error::new(
        "secret_grant",
        format!(
            "{SETTINGS_PATH} is missing. Create it on the host running Hub to use provider grants."
        ),
    )
}

fn load_settings() -> Result<Option<Settings>> {
    let home = Home::locate(&Overrides::from_environment())
        .map_err(|_| settings_error("could not locate the Hub user directory"))?;
    let path = home.dir().join("process-secrets.yml");
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(settings_error(format!(
                "could not inspect the file ({error})"
            )));
        }
    }
    check_settings_directory(home.dir())?;
    let bytes =
        private_bytes(&path, CONFIG_LIMIT).map_err(|error| settings_error(error.message))?;
    let settings = parse_settings(&bytes)?;
    if settings.version != 1 {
        return Err(settings_error("version must be 1"));
    }
    if settings.grants.len() > 512 {
        return Err(settings_error("grants must contain at most 512 entries"));
    }
    for (name, grant) in &settings.grants {
        let invalid = if !grant.project.is_absolute() {
            Some("project must be an absolute resolved path")
        } else if !configuration::secrets::identifier(&grant.environment) {
            Some("environment must be a valid identifier")
        } else {
            grant.destination_error()
        };
        if let Some(message) = invalid {
            return Err(settings_error(format!(
                "grant {}: {message}",
                diagnostic_field(name).unwrap_or("<unavailable>")
            )));
        }
    }
    Ok(Some(settings))
}

fn check_settings_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            settings_error(format!(
                "could not inspect the Hub user directory ({error})"
            ))
        })?;
        if !metadata.is_dir() {
            return Err(settings_error("~/.hub must be a real directory"));
        }
        if metadata.uid() != nix::unistd::geteuid().as_raw() || metadata.mode() & 0o077 != 0 {
            return Err(settings_error(
                "~/.hub must have owner-only permissions (mode 0700)",
            ));
        }
    }
    #[cfg(windows)]
    canonic_process_kit::endpoint::check_private_directory(path)
        .map_err(|_| settings_error("~/.hub must be an owner-private local directory"))?;
    Ok(())
}

fn parse_settings(bytes: &[u8]) -> Result<Settings> {
    let mut track = serde_path_to_error::Track::new();
    let options = serde_saphyr::options! { with_snippet: false };
    serde_saphyr::with_deserializer_from_slice_with_options(bytes, options, |deserializer| {
        Settings::deserialize(serde_path_to_error::Deserializer::new(
            deserializer,
            &mut track,
        ))
    })
    .map_err(|error| {
        use serde_saphyr::Error as YamlError;
        let detail = match error.without_snippet() {
            YamlError::SerdeMissingField { field, .. } => format!("missing required field {field}"),
            YamlError::SerdeUnknownField { .. } => "unknown field".into(),
            YamlError::Message { msg, .. } if msg == "duplicate grant destination" => msg.clone(),
            YamlError::Message { msg, .. } if msg.starts_with(providers::BIND_ERROR_PREFIX) => {
                msg.clone()
            }
            _ => "invalid YAML or field value".into(),
        };
        let path = track.path().to_string();
        let field = diagnostic_field(&path)
            .filter(|path| *path != ".")
            .map_or_else(String::new, |field| format!(" at {field}"));
        let location = error.location().map_or_else(String::new, |location| {
            format!(" (line {}, column {})", location.line(), location.column())
        });
        settings_error(format!("{detail}{field}{location}"))
    })
}

fn diagnostic_field(path: &str) -> Option<&str> {
    (path.len() <= 160
        && path.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'[' | b']' | b'?')
        }))
    .then_some(path)
}

fn read_assertion(path: &Path) -> Result<Zeroizing<String>> {
    let error = || {
        Error::new(
            "secret_sign_in_required",
            "provision the configured private CI workload assertion file",
        )
    };
    if !path.is_absolute() {
        return Err(error());
    }
    let bytes = private_bytes(path, providers::VALUE_LIMIT).map_err(|_| error())?;
    let value = std::str::from_utf8(&bytes).map_err(|_| error())?.trim();
    if value.is_empty() || value.contains(char::is_whitespace) {
        return Err(error());
    }
    Ok(Zeroizing::new(value.into()))
}

pub(crate) fn private_bytes(path: &Path, limit: usize) -> Result<Zeroizing<Vec<u8>>> {
    let file = open_regular(path).map_err(|error| {
        if error.code == "io_error" {
            Error::new(
                "secret_input",
                format!("could not open the file ({})", error.message),
            )
        } else {
            error
        }
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        if metadata.uid() != nix::unistd::geteuid().as_raw() {
            return Err(Error::new(
                "secret_input",
                "the file must be owned by the account running Hub",
            ));
        }
        if metadata.mode() & 0o077 != 0 {
            return Err(Error::new(
                "secret_input",
                "the file must have owner-only permissions (mode 0600)",
            ));
        }
    }
    #[cfg(windows)]
    canonic_process_kit::endpoint::check_private_child_file(&file)
        .map_err(|_| Error::new("secret_input", "the file must be owner-private"))?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            Error::new("secret_input", format!("could not read the file ({error})"))
        })?;
    if bytes.len() > limit {
        return Err(Error::new(
            "secret_input",
            format!("the file exceeds the {limit}-byte size limit"),
        ));
    }
    Ok(bytes)
}

fn open_regular(path: &Path) -> Result<fs::File> {
    let error = || Error::new("secret_input", "secret source is not a regular file");
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(error());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(error());
    }
    Ok(file)
}
