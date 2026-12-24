//! Optional host-defined registration surfaces. The application supplies
//! reviewed destinations, native entries, plan authorization and private
//! receipt storage. No product-specific workflow or implied tool approvals.
use crate::{Error, Format, Result, Scope, document, storage};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

/// A resolved native map. Each key is literal, including any dots.
#[derive(Clone, PartialEq, Eq)]
pub struct Destination {
    pub file: PathBuf,
    pub format: Format,
    pub keys: Vec<String>,
}

/// A trusted host descriptor. Supply the actual resolved profile paths.
/// A refused scope remains visible to discovery with the supplied reason.
#[derive(Clone, PartialEq, Eq)]
pub struct Host {
    pub id: String,
    pub label: String,
    pub executables: Vec<String>,
    pub project: std::result::Result<Destination, String>,
    pub user: std::result::Result<Destination, String>,
}

impl Host {
    /// Register servers in a specific T3 Code environment's settings file.
    /// Use `entries::t3` for the native connection shape.
    #[must_use]
    pub fn t3(settings: PathBuf) -> Self {
        Self {
            id: "t3".into(),
            label: "T3 Code".into(),
            executables: vec!["t3".into()],
            project: Err("Select a T3 Code project ID for project overrides".into()),
            user: Ok(Destination {
                file: settings,
                format: Format::Json,
                keys: vec!["mcpServers".into()],
            }),
        }
    }

    /// Target one T3 Code project in the environment settings file. The
    /// project ID is a literal key. User scope still edits the environment.
    ///
    /// # Errors
    /// Refuses a missing or malformed project ID.
    pub fn t3_project(settings: PathBuf, project: &str) -> Result<Self> {
        if !valid(project) {
            return Err(Error::invalid("Invalid T3 Code project ID"));
        }
        Ok(Self {
            project: Ok(Destination {
                file: settings.clone(),
                format: Format::Json,
                keys: vec![
                    "projectSettingsOverrides".into(),
                    project.into(),
                    "mcpServers".into(),
                ],
            }),
            ..Self::t3(settings)
        })
    }

    /// # Errors
    /// Reports the descriptor's explicit refusal for an unsupported scope.
    pub fn destination(&self, scope: Scope) -> Result<&Destination> {
        match scope {
            Scope::Project => &self.project,
            Scope::User => &self.user,
        }
        .as_ref()
        .map_err(|reason| Error::selection(reason.clone()))
    }
}

pub struct Catalog {
    revision: String,
    hosts: BTreeMap<String, Host>,
}

fn validate_path(path: &Path) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(Error::invalid(
            "An absolute resolved configuration path is required",
        ));
    }
    Ok(())
}

fn valid(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

impl Catalog {
    /// A revision identifies all host descriptors and profile selections.
    ///
    /// # Errors
    /// Rejects ambiguous identities, relative paths, invalid scope descriptors
    /// and unsupported nested maps.
    pub fn new(revision: &str, hosts: impl IntoIterator<Item = Host>) -> Result<Self> {
        if !valid(revision) {
            return Err(Error::invalid("Missing catalog revision"));
        }
        let mut catalog = Self {
            revision: revision.into(),
            hosts: BTreeMap::new(),
        };
        for host in hosts {
            if !valid(&host.id)
                || !valid(&host.label)
                || catalog.hosts.contains_key(&host.id)
                || host.executables.iter().any(|s| {
                    !valid(s) || s.contains(['/', '\\', ':']) || matches!(s.as_str(), "." | "..")
                })
            {
                return Err(Error::invalid("Invalid or duplicate host descriptor"));
            }
            for location in [&host.project, &host.user] {
                match location {
                    Ok(dest) => {
                        validate_path(&dest.file)?;
                        if dest.keys.is_empty()
                            || dest.keys.iter().any(|s| !valid(s))
                            || (dest.keys.len() > 1
                                && !matches!(dest.format, Format::Json | Format::Jsonc))
                        {
                            return Err(Error::invalid("Invalid native registration map"));
                        }
                    }
                    Err(reason) if !valid(reason) => {
                        return Err(Error::invalid("Missing scope refusal reason"));
                    }
                    Err(_) => {}
                }
            }
            catalog.hosts.insert(host.id.clone(), host);
        }
        Ok(catalog)
    }

    /// Metadata only. Presence is independent of scope support and consent.
    pub fn discover<'a>(&'a self, paths: &'a [PathBuf]) -> impl Iterator<Item = (&'a Host, bool)> {
        self.probes(paths)
            .map(|(host, result)| (host, result.is_ok()))
    }

    /// Search each host's aliases without executing them. Keep successful
    /// paths private and check launch policy separately.
    pub fn probes<'a>(
        &'a self,
        paths: &'a [PathBuf],
    ) -> impl Iterator<Item = (&'a Host, crate::detection::Probe)> {
        self.hosts
            .values()
            .map(move |host| (host, crate::detection::locate(&host.executables, paths)))
    }

    /// Prepare one scoped entry. Bind an existing receipt to this application
    /// identity outside the library. A matching unowned entry stays unowned.
    ///
    /// # Errors
    /// Rejects conflicting or changed entries, missing scope support, invalid
    /// documents and attempts to remove an unowned registration.
    pub fn prepare(
        &self,
        host: &str,
        scope: Scope,
        name: &str,
        desired: Option<&Value>,
        previous: Option<&Receipt>,
    ) -> Result<Plan> {
        if !valid(name) || desired.is_some_and(|v| !v.is_object()) {
            return Err(Error::invalid("Invalid native registration"));
        }
        let descriptor = self
            .hosts
            .get(host)
            .ok_or_else(|| Error::selection("Unknown registration host"))?;
        let destination = descriptor.destination(scope)?;
        let before = storage::read(&destination.file)?;
        let empty = if destination.format == Format::Toml {
            ""
        } else {
            "{}"
        };
        let keys = destination
            .keys
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let (current, after) = document::edit_path(
            before.as_deref().unwrap_or(empty),
            destination.format,
            &keys,
            name,
            desired,
        )?;
        let identity = Identity {
            host: host.into(),
            project: matches!(scope, Scope::Project),
            path: storage::identity(&destination.file),
            format: destination.format,
            keys: destination.keys.clone(),
            name: name.into(),
        };
        let action = match (previous, current.as_ref(), desired) {
            (Some(receipt), value, _)
                if receipt.identity != identity
                    || value.is_none_or(|entry| receipt.digest != digest(entry)) =>
            {
                return Err(conflict());
            }
            (None, None, Some(_)) => Action::Install,
            (None, Some(actual), Some(wanted)) if actual == wanted => Action::Shared,
            (None, _, _) => return Err(conflict()),
            (Some(_), _, None) => Action::Remove,
            (Some(_), Some(actual), Some(wanted)) if actual == wanted => Action::Keep,
            (Some(_), _, Some(_)) => Action::Update,
        };
        if matches!(action, Action::Install | Action::Update | Action::Remove) {
            let (written, _) = document::edit_path(&after, destination.format, &keys, name, None)?;
            if written.as_ref() != desired {
                return Err(Error::invalid("Native registration did not round trip"));
            }
        }
        let receipt = desired
            .filter(|_| action != Action::Shared)
            .map(|value| Receipt {
                version: Version::V1,
                identity,
                digest: digest(value),
            });
        Ok(Plan {
            revision: self.revision.clone(),
            host: descriptor.clone(),
            scope,
            before,
            after,
            action,
            receipt,
        })
    }
}

fn conflict() -> Error {
    Error::Conflict("Registration ownership or reviewed input changed".into())
}

fn digest(entry: &Value) -> String {
    let mut sorted = entry.clone();
    sorted.sort_all_objects();
    storage::hex(&Sha256::digest(sorted.to_string().as_bytes()))
}

#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Identity {
    host: String,
    project: bool,
    path: String,
    format: Format,
    keys: Vec<String>,
    name: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Version {
    V1,
}

/// Store privately. This record is a comparison baseline, never authority.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    version: Version,
    identity: Identity,
    digest: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Install,
    Update,
    Remove,
    Keep,
    Shared,
}

pub struct Plan {
    revision: String,
    host: Host,
    scope: Scope,
    before: Option<String>,
    after: String,
    action: Action,
    receipt: Option<Receipt>,
}

impl Plan {
    #[must_use]
    pub fn action(&self) -> Action {
        self.action
    }

    /// Private whole-document review. Do not log or publish these values.
    #[must_use]
    pub fn documents(&self) -> (Option<&str>, Option<&str>) {
        let before = self.before.as_deref();
        (
            before,
            if matches!(self.action, Action::Keep | Action::Shared) {
                before
            } else {
                Some(&self.after)
            },
        )
    }

    /// Proposed receipt for a caller-owned write-ahead journal. Promote it
    /// only after applying the exact plan or reconciling an interrupted write.
    #[must_use]
    pub fn proposed(&self) -> Option<&Receipt> {
        self.receipt.as_ref()
    }

    /// Apply after authorization using the same lock root as other setup
    /// writers. Compare the selected descriptor and exact file under lock.
    ///
    /// # Errors
    /// Refuses stale review, lock contention and publication failures.
    pub fn apply(self, catalog: &Catalog, state: &Path) -> Result<Option<Receipt>> {
        validate_path(state)?;
        if self.revision != catalog.revision || catalog.hosts.get(&self.host.id) != Some(&self.host)
        {
            return Err(conflict());
        }
        let file = &self.host.destination(self.scope)?.file;
        let _guard = storage::lock(state, &storage::identity(file))?;
        if storage::read(file)? != self.before {
            return Err(conflict());
        }
        if !matches!(self.action, Action::Keep | Action::Shared) {
            storage::write(
                file,
                &self.after,
                self.before.is_none(),
                self.before.as_deref(),
            )?;
        }
        Ok(self.receipt)
    }
}
