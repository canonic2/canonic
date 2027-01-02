//! Private approval records for project-suggested development grants.

use super::{
    CONFIG_LIMIT, DEVELOPMENT, Grant, GrantDestination, Home, Overrides, Result,
    grant_destinations, private_bytes, providers::Provider,
};
use crate::features::configuration::secrets::Suggestion;
use crate::workspaces::Error;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

const DIRECTORY: &str = "process-secret-grants";

struct Record {
    home: Home,
    path: PathBuf,
    project_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredApproval {
    project_id: String,
    provider: Provider,
    #[serde(deserialize_with = "grant_destinations")]
    destinations: Option<BTreeSet<GrantDestination>>,
}

impl Record {
    fn locate(project_id: &str, name: &str) -> Result<Self> {
        Self::at(
            Home::locate(&Overrides::from_environment()).map_err(|_| {
                Error::new(
                    "secret_grant",
                    "could not locate the private Hub user directory",
                )
            })?,
            project_id,
            name,
        )
    }

    fn at(home: Home, project_id: &str, name: &str) -> Result<Self> {
        let id = crate::execution::process::digest(&(project_id, name))?;
        let path = home.dir().join(DIRECTORY).join(format!("{id}.json"));
        Ok(Self {
            home,
            path,
            project_id: project_id.into(),
        })
    }

    fn directory(&self) -> &Path {
        self.path.parent().expect("approval directory")
    }

    fn load(&self, project: &Path) -> Result<Option<Grant>> {
        match fs::symlink_metadata(&self.path) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(invalid_record(error)),
        }
        check_directory(self.home.dir())?;
        check_directory(self.directory())?;
        let bytes = private_bytes(&self.path, CONFIG_LIMIT)
            .map_err(|error| invalid_record(error.message))?;
        let StoredApproval {
            project_id,
            provider,
            destinations,
        } = serde_json::from_slice(&bytes)
            .map_err(|_| invalid_record("invalid approval schema"))?;
        if project_id != self.project_id {
            return Err(invalid_record(
                "approval belongs to a different registered project",
            ));
        }
        let grant = Grant {
            project: project.into(),
            target: None,
            member: None,
            file: None,
            variable: None,
            environment: DEVELOPMENT.into(),
            checkout: None,
            revision: None,
            provider,
            destinations,
        };
        if grant.destination_error().is_some() {
            return Err(invalid_record("invalid approval scope"));
        }
        Ok(Some(grant))
    }

    #[cfg(test)]
    fn publish(&self, previous: Option<&Grant>, grant: &Grant) -> Result<()> {
        use crate::workspaces::storage;
        use std::io::Write as _;
        self.home
            .private_dir(self.directory())
            .map_err(invalid_record)?;
        check_directory(self.home.dir())?;
        check_directory(self.directory())?;
        let mut options = storage::options();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK);
        }
        let lock = options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.path.with_extension("lock"))
            .map_err(invalid_record)?;
        lock.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => Error::new(
                "secret_grant_review_changed",
                "another approval is being saved. Review the grant again",
            ),
            fs::TryLockError::Error(error) => invalid_record(error),
        })?;
        let current = self.load(&grant.project)?;
        if storage::encode(&current.as_ref())? != storage::encode(&previous)? {
            return Err(Error::new(
                "secret_grant_review_changed",
                "the host approval changed during review. Review the grant again",
            ));
        }
        let bytes = serde_json::to_vec(&json!({
            "project_id": self.project_id, "provider": grant.provider, "destinations":grant.destinations
        }))?;
        if bytes.len() > CONFIG_LIMIT {
            return Err(invalid_record("approval exceeds the size limit"));
        }
        // An elevated Windows session gives ordinary new files to the
        // Administrators group; a private record belongs to the user.
        #[cfg(windows)]
        let mut candidate = tempfile::Builder::new()
            .make_in(self.directory(), |path| {
                canonic_supervisor_kit::endpoint::lock_private_file(path)
                    .map_err(std::io::Error::other)
            })
            .map_err(invalid_record)?;
        #[cfg(not(windows))]
        let mut candidate =
            tempfile::NamedTempFile::new_in(self.directory()).map_err(invalid_record)?;
        candidate.write_all(&bytes).map_err(invalid_record)?;
        storage::sync(candidate.as_file()).map_err(invalid_record)?;
        candidate
            .persist(&self.path)
            .map_err(|error| invalid_record(error.error))?;
        storage::sync_directory(self.directory()).map_err(invalid_record)
    }
}

fn check_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path).map_err(invalid_record)?;
        if !meta.is_dir()
            || meta.uid() != nix::unistd::geteuid().as_raw()
            || meta.mode() & 0o077 != 0
        {
            return Err(invalid_record(
                "approval directories must be real, owner-private directories",
            ));
        }
    }
    #[cfg(windows)]
    canonic_supervisor_kit::endpoint::check_private_directory(path).map_err(invalid_record)?;
    Ok(())
}

fn invalid_record(error: impl std::fmt::Display) -> Error {
    Error::new("secret_grant", format!("~/.hub/{DIRECTORY}: {error}"))
}

fn covers(grant: &Grant, project: &Path, suggestion: &Suggestion) -> bool {
    grant.project == project
        && suggestion.provider.matches(&grant.provider)
        && suggestion
            .destinations
            .iter()
            .all(|destination| grant.allows(destination))
}

pub(super) fn admit(
    project: &Path,
    project_id: &str,
    name: &str,
    suggestion: &Suggestion,
    destination: &GrantDestination,
) -> Result<Grant> {
    if !suggestion.destinations.contains(destination) {
        return Err(Error::new(
            "secret_grant_destination",
            format!(
                "add this destination to secret_grants/{name}/destinations before requesting approval"
            ),
        ));
    }
    let grant = Record::locate(project_id, name)?.load(project)?;
    if let Some(grant) = grant.filter(|grant| covers(grant, project, suggestion)) {
        return Ok(grant);
    }
    let mut error = Error::new(
        "secret_grant_approval",
        format!(
            "grant {name} needs host approval. Run `hub secret approve {name} --dry-run` in the selected checkout to review it"
        ),
    );
    error.context.insert("grant".into(), json!(name));
    Err(error)
}

pub(crate) struct Review {
    record: Record,
    project: PathBuf,
    name: String,
    suggestion: Suggestion,
    previous: Option<Grant>,
}

impl Review {
    pub(crate) fn load(
        project: &Path,
        project_id: &str,
        name: &str,
        suggestion: Suggestion,
    ) -> Result<Self> {
        Self::read(Record::locate(project_id, name)?, project, name, suggestion)
    }

    fn read(record: Record, project: &Path, name: &str, suggestion: Suggestion) -> Result<Self> {
        let previous = record.load(project)?;
        Ok(Self {
            record,
            project: project.into(),
            name: name.into(),
            suggestion,
            previous,
        })
    }

    pub(crate) fn view(&self) -> Value {
        let previous = self.previous.as_ref();
        let destinations = &self.suggestion.destinations;
        let added: Vec<_> = destinations
            .iter()
            .filter(|destination| previous.is_none_or(|grant| !grant.allows(destination)))
            .collect();
        let removed: Vec<_> = previous
            .and_then(|grant| grant.destinations.as_ref())
            .into_iter()
            .flatten()
            .filter(|destination| !destinations.contains(destination))
            .collect();
        let previous_source = previous.and_then(|grant| grant.provider.shared_source());
        let provider = &self.suggestion.provider;
        let source_changed = previous.is_some() && previous_source.as_ref() != Some(provider);
        let approved = previous.is_some() && !source_changed && added.is_empty();
        json!({"grant":self.name,"project":self.project,"project_id":self.record.project_id,"approval_file":self.record.path,"provider":provider,"destinations":destinations,
            "approved":approved, "source_changed":source_changed, "previous_provider":previous_source,
            "added_destinations":added,"removed_destinations":removed})
    }

    #[cfg(test)]
    fn publish(&self, authentication: Value) -> Result<()> {
        let mut provider = json!(self.suggestion.provider);
        provider["auth"] = authentication;
        let provider: super::providers::Provider =
            serde_json::from_value(provider).map_err(|_| {
                Error::new(
                    "secret_grant_authentication",
                    "invalid host authentication settings",
                )
            })?;
        let grant = Grant {
            project: self.project.clone(),
            target: None,
            member: None,
            file: None,
            variable: None,
            environment: DEVELOPMENT.into(),
            checkout: None,
            revision: None,
            provider,
            destinations: Some(self.suggestion.destinations.iter().cloned().collect()),
        };
        self.record.publish(self.previous.as_ref(), &grant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_pins_source_project_and_destinations_and_fences_an_overlapping_review() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::locate(&Overrides {
            user_dir: Some(temp.path().join("hub")),
            ..Default::default()
        })
        .unwrap();
        let project = temp.path().join("project");
        let project_id = "a".repeat(32);
        let name = "app-token";
        let mut suggestion: Suggestion = serde_json::from_value(json!({
            "provider":{"kind":"doppler","project":"app","config":"dev","key":"TOKEN"},
            "destinations":[{"target":"api","variable":"TOKEN"},{"target":"worker","variable":"TOKEN"}]
        })).unwrap();
        let record = || Record::at(home.clone(), &project_id, name).unwrap();
        let review = |suggestion: &Suggestion| {
            Review::read(record(), &project, name, suggestion.clone()).unwrap()
        };
        let first = review(&suggestion);
        let competing = review(&suggestion);
        assert_eq!(first.view()["approved"], false);
        assert!(!home.dir().exists());
        let auth = json!({"kind":"keychain","entry":"fixture"});
        first.publish(auth.clone()).unwrap();
        assert_eq!(
            competing.publish(auth.clone()).unwrap_err().code,
            "secret_grant_review_changed"
        );
        assert_eq!(review(&suggestion).view()["approved"], true);
        assert!(!home.dir().join("process-secrets.yml").exists());

        let relocated = temp.path().join("relocated");
        let renamed = Review::read(record(), &relocated, name, suggestion.clone()).unwrap();
        assert_eq!(renamed.view()["approved"], true);
        assert_eq!(
            renamed.view()["approval_file"],
            first.view()["approval_file"]
        );
        let approval = record().load(&relocated).unwrap().unwrap();
        assert!(covers(&approval, &relocated, &suggestion));
        assert!(
            Record::at(home.clone(), &"b".repeat(32), name)
                .unwrap()
                .load(&project)
                .unwrap()
                .is_none()
        );
        let worker = suggestion.destinations.pop().unwrap();
        let narrowed = review(&suggestion).view();
        assert_eq!(narrowed["approved"], true);
        assert_eq!(narrowed["removed_destinations"][0]["target"], "worker");
        suggestion.destinations[0].variable = "OTHER".into();
        let changed = review(&suggestion);
        let view = changed.view();
        assert_eq!(view["approved"], false);
        assert_eq!(view["added_destinations"][0]["variable"], "OTHER");
        changed.publish(auth).unwrap();
        suggestion.destinations.push(worker);
        assert_eq!(review(&suggestion).view()["approved"], false);
        suggestion.destinations.pop();
        let crate::features::configuration::secrets::ProviderSource::Doppler { config, .. } =
            &mut suggestion.provider
        else {
            panic!("expected Doppler")
        };
        *config = "prod".into();
        let view = review(&suggestion).view();
        assert_eq!(view["approved"], false);
        assert_eq!(view["previous_provider"]["config"], "dev");
        assert_eq!(view["provider"]["config"], "prod");
        assert!(view.get("auth").is_none());

        let previous = record().load(&project).unwrap().unwrap();
        let mut pinned = record().load(&project).unwrap().unwrap();
        pinned.provider=serde_json::from_value(json!({"kind":"1password-cli","reference":"op://team/app/token","executable":"/private/op","account":"private-account"})).unwrap();
        record().publish(Some(&previous), &pinned).unwrap();
        suggestion.provider =
            serde_json::from_value(json!({"kind":"1password","reference":"op://team/app/token"}))
                .unwrap();
        let view = review(&suggestion).view();
        assert_eq!(view["approved"], true);
        assert!(!view.to_string().contains("private-account"));
        assert!(!view.to_string().contains("/private/op"));
        suggestion.provider =
            serde_json::from_value(json!({"kind":"1password","reference":"op://team/other/token"}))
                .unwrap();
        assert_eq!(review(&suggestion).view()["approved"], false);
    }
}
