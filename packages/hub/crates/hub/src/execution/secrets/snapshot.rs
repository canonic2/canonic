//! A generation's private delivery material. Plans retain only a binding, digest and provenance.

#[cfg(unix)]
use super::{Prepared, Resolved, files, private_bytes};
#[cfg(unix)]
use crate::integrations::mcp_auth::{Home, Overrides};
use crate::workspaces::model::Identity;
#[cfg(unix)]
use crate::workspaces::{
    model::{Binding, Error, Result},
    storage,
};
#[cfg(unix)]
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use serde_json::Value;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
#[cfg(unix)]
use zeroize::Zeroizing;

#[cfg(unix)]
const LIMIT: usize = 2 * 1024 * 1024;
#[cfg(unix)]
const KEY_BYTES: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    name: String,
    identity: Identity,
    project_identity: Identity,
    digest: String,
    authority: String,
    pub(crate) sources: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) has_files: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch: Option<LaunchAuthority>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum LaunchAuthority {
    Development,
    ProtectedRevision(String),
}

#[cfg(unix)]
impl Snapshot {
    fn directory(&self, project: &Path) -> Result<Option<Binding>> {
        if self.project_identity.is_unset()
            || !self.project_identity.matches(&storage::identity(project)?)
        {
            return Ok(None);
        }
        self.staged_binding().map(Some)
    }

    fn staged_binding(&self) -> Result<Binding> {
        let Some(suffix) = self.name.strip_prefix("input-") else {
            return Err(unavailable());
        };
        if suffix.is_empty()
            || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            || self.identity.is_unset()
        {
            return Err(unavailable());
        }
        Ok(Binding {
            path: home()?.1.join(&self.name),
            identity: self.identity.clone(),
        })
    }

    fn read(&self, project: &Path, checkout: &Binding) -> Result<Resolved> {
        match &self.launch {
            Some(LaunchAuthority::Development) => {}
            Some(LaunchAuthority::ProtectedRevision(revision)) => {
                super::verify_delivery_revision(checkout, revision)?;
            }
            None => {
                return Err(Error::new(
                    "secret_delivery",
                    "staged inputs have no launch authority, start a new execution",
                ));
            }
        }
        let directory = self.directory(project)?.ok_or_else(unavailable)?;
        storage::verify(&directory).map_err(|_| unavailable())?;
        let bytes =
            private_bytes(&directory.path.join("inputs.json"), LIMIT).map_err(|_| unavailable())?;
        let expected = self
            .digest
            .strip_prefix("hmac-sha256:")
            .ok_or_else(unavailable)?;
        let expected = URL_SAFE_NO_PAD
            .decode(expected)
            .map_err(|_| unavailable())?;
        let key = load_key(directory.path.parent().ok_or_else(unavailable)?)?;
        if ring::hmac::verify(&key, &bytes, &expected).is_err() {
            return Err(unavailable());
        }
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }

    pub(crate) fn compose_startup(
        &self,
        project: &Path,
        checkout: &Binding,
        model: &Value,
    ) -> Result<PathBuf> {
        let values = self.read(project, checkout)?;
        let mut model = compose_model(model, &values.members)?;
        let directory = self.directory(project)?.ok_or_else(unavailable)?;
        storage::verify(&directory).map_err(|_| unavailable())?;
        for (index, file) in values.files.iter().enumerate() {
            let member = file.member.as_deref().ok_or_else(unavailable)?;
            let target = super::compose_file_path(&file.name, file.path.as_deref());
            super::check_compose_file(&model, member, &target)?;
            let source = format!("hub-managed-{index}");
            let path = directory.path.join(&source);
            storage::atomic(&path, file.content.as_bytes())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o444))?;
            }
            mount_compose_file(&mut model, member, &target, &source, &path)?;
        }
        let path = directory.path.join("compose-start.json");
        let bytes = Zeroizing::new(serde_json::to_vec(&model).map_err(|_| unavailable())?);
        storage::atomic(&path, &bytes).map_err(|_| unavailable())?;
        Ok(path)
    }

    pub(crate) fn prepare_native(&self, project: &Path, checkout: &Binding) -> Result<Resolved> {
        let mut values = self.read(project, checkout)?;
        if self.has_files {
            let directory = self.directory(project)?.ok_or_else(unavailable)?;
            storage::verify(&directory).map_err(|_| unavailable())?;
            for (index, file) in values.files.iter().enumerate() {
                if file.member.is_some() {
                    return Err(unavailable());
                }
                let path = if let Some(path) = &file.path {
                    let receipt = directory.path.join(format!("checkout-{index}.json"));
                    files::launch(checkout, path, file.content.as_bytes(), &receipt)?
                } else {
                    let path = directory.path.join(format!("file-{index}"));
                    storage::atomic(&path, file.content.as_bytes())?;
                    path
                };
                values.native.insert(
                    file.name.clone(),
                    path.into_os_string()
                        .into_string()
                        .map_err(|_| unavailable())?,
                );
            }
        }
        self.consume(project)?;
        Ok(values)
    }

    pub(crate) fn consume(&self, project: &Path) -> Result<()> {
        if !self.has_files {
            return self.cleanup(project);
        }
        let directory = self.directory(project)?.ok_or_else(unavailable)?;
        storage::verify(&directory).map_err(|_| unavailable())?;
        for name in ["inputs.json", "compose-start.json"] {
            match fs::remove_file(directory.path.join(name)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn cleanup(&self, project: &Path) -> Result<()> {
        let Some(directory) = self.directory(project)? else {
            let staged = self.staged_binding()?;
            return match staged.path.symlink_metadata() {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
                Ok(_) => Err(Error::new(
                    "secret_cleanup_owner",
                    "private staged inputs still exist under another project identity; recover from the source project",
                )),
            };
        };
        if self.has_files && directory.path.symlink_metadata().is_ok() {
            storage::verify(&directory).map_err(|_| unavailable())?;
            for entry in fs::read_dir(&directory.path)? {
                let entry = entry?;
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("checkout-"))
                    && entry.path().extension() == Some(std::ffi::OsStr::new("json"))
                {
                    files::cleanup(&entry.path())?;
                }
            }
        }
        remove(&directory)
    }

    pub(crate) fn fingerprint(&self) -> (&str, &str) {
        (&self.digest, &self.authority)
    }
}

#[cfg(unix)]
fn mount_compose_file(
    model: &mut Value,
    member: &str,
    target: &str,
    source: &str,
    path: &Path,
) -> Result<()> {
    if model.get("secrets").is_none() {
        model["secrets"] = serde_json::json!({});
    }
    let secrets = model["secrets"].as_object_mut().ok_or_else(unavailable)?;
    if secrets.contains_key(source) {
        return Err(unavailable());
    }
    secrets.insert(
        source.into(),
        serde_json::json!({"file":path.to_str().ok_or_else(unavailable)?.replace('$', "$$")}),
    );
    let service = model["services"].get_mut(member).ok_or_else(unavailable)?;
    if service.get("secrets").is_none() {
        service["secrets"] = serde_json::json!([]);
    }
    service["secrets"]
        .as_array_mut()
        .ok_or_else(unavailable)?
        .push(serde_json::json!({"source":source,"target":target}));
    Ok(())
}

#[cfg(unix)]
fn compose_model(
    model: &Value,
    members: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<Value> {
    let mut model = model.clone();
    for (name, inputs) in members {
        let service = model["services"].get_mut(name).ok_or_else(unavailable)?;
        if service.get("environment").is_none() {
            service["environment"] = serde_json::json!({});
        }
        let env = service["environment"]
            .as_object_mut()
            .ok_or_else(unavailable)?;
        for (key, value) in inputs {
            if env.contains_key(key) {
                return Err(unavailable());
            }
            env.insert(key.clone(), Value::String(value.replace('$', "$$")));
        }
    }
    Ok(model)
}

#[cfg(unix)]
fn home() -> Result<(Home, PathBuf)> {
    let home = Home::locate(&Overrides::from_environment()).map_err(|_| unavailable())?;
    let path = home.dir().join("state/process-secrets");
    Ok((home, path))
}

#[cfg(unix)]
fn unavailable() -> Error {
    Error::new(
        "secret_delivery",
        "generation's private secret delivery material is unavailable or changed",
    )
}

#[cfg(unix)]
fn load_key(directory: &Path) -> Result<ring::hmac::Key> {
    let path = directory.with_extension("key");
    let key = private_bytes(&path, KEY_BYTES).map_err(|_| unavailable())?;
    if key.len() != KEY_BYTES {
        return Err(unavailable());
    }
    Ok(ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &key))
}

#[cfg(unix)]
fn stage_key(directory: &Path) -> Result<ring::hmac::Key> {
    let path = directory.with_extension("key");
    if let Err(error) = path.symlink_metadata() {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(unavailable());
        }
        let mut key = Zeroizing::new([0; KEY_BYTES]);
        getrandom::fill(&mut *key).map_err(|_| unavailable())?;
        let mut pending = tempfile::NamedTempFile::new_in(directory)?;
        pending.write_all(&*key)?;
        storage::sync(pending.as_file())?;
        match pending.persist_noclobber(&path) {
            Ok(_) => storage::sync(&fs::File::open(path.parent().ok_or_else(unavailable)?)?)?,
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(unavailable()),
        }
    }
    load_key(directory)
}

#[cfg(unix)]
fn remove(binding: &Binding) -> Result<()> {
    match fs::symlink_metadata(&binding.path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => {
            result?;
        }
    }
    storage::verify(binding).map_err(|_| unavailable())?;
    fs::remove_dir_all(&binding.path).map_err(|_| unavailable())
}

/// Staged inputs that Unix runtime admission keeps or removes.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct Pending {
    directories: Vec<(String, Binding)>,
}

#[cfg(unix)]
impl Pending {
    pub(crate) fn keep(&mut self) {
        self.directories.clear();
    }
    pub(crate) fn stage(
        &mut self,
        project: &Path,
        checkout: &Path,
        prepared: Prepared,
    ) -> Result<Snapshot> {
        let (home, directory) = home()?;
        home.private_dir(&directory).map_err(|_| unavailable())?;
        let directory = directory.canonicalize()?;
        if directory.starts_with(project) || directory.starts_with(checkout) {
            return Err(Error::new(
                "secret_delivery",
                "private secret staging must be outside the project and checkout",
            ));
        }
        let project_identity = storage::identity(project)?;
        let encoded =
            Zeroizing::new(serde_json::to_vec(&prepared.values).map_err(|_| unavailable())?);
        if encoded.len() > LIMIT {
            return Err(Error::new(
                "secret_input_limit",
                "secret inputs exceed the 2 MiB generation limit",
            ));
        }
        let tag = ring::hmac::sign(&stage_key(&directory)?, &encoded);
        let digest = format!("hmac-sha256:{}", URL_SAFE_NO_PAD.encode(tag));
        let temporary = tempfile::Builder::new()
            .prefix("input-")
            .tempdir_in(&directory)?;
        let binding = storage::binding(temporary.path())?;
        if binding.path != temporary.path() {
            return Err(unavailable());
        }
        let name = binding
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(unavailable)?
            .to_owned();
        storage::atomic(&binding.path.join("inputs.json"), &encoded)?;
        let identity = binding.identity.clone();
        self.directories.push((name.clone(), binding));
        let _ = temporary.keep();
        Ok(Snapshot {
            name,
            identity,
            project_identity,
            digest,
            authority: prepared.authority,
            sources: prepared.sources,
            has_files: !prepared.values.files.is_empty(),
            launch: Some(prepared.approved_revision.map_or(
                LaunchAuthority::Development,
                LaunchAuthority::ProtectedRevision,
            )),
        })
    }

    pub(crate) fn admit<'a>(
        &mut self,
        plans: impl Iterator<Item = &'a super::super::process::model::Plan>,
    ) {
        let kept: BTreeSet<_> = plans
            .filter_map(|plan| Some(&plan.secrets.as_ref()?.name))
            .collect();
        self.directories.retain(|(name, _)| !kept.contains(name));
    }
}

#[cfg(unix)]
impl Drop for Pending {
    fn drop(&mut self) {
        for (_, directory) in &self.directories {
            let _ = remove(directory);
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn managed_mount_cannot_overlap_a_selected_members_existing_mounts() {
        let model = json!({"services":{
            "controller":{"configs":[{"source":"config","target":"/app/.env"}]},
            "runner":{"volumes":[{"target":"/run/secrets"}],"tmpfs":["/scratch:mode=700"]}
        }});
        assert!(super::super::check_compose_file(&model, "controller", "/app/.env/child").is_err());
        assert!(super::super::check_compose_file(&model, "runner", "/run/secrets/key").is_err());
        assert!(super::super::check_compose_file(&model, "runner", "/app/.env").is_ok());
        for target in ["/scratch", "/scratch/.env"] {
            assert_eq!(
                super::super::check_compose_file(&model, "runner", target)
                    .unwrap_err()
                    .code,
                "secret_file_conflict"
            );
        }
    }

    #[test]
    #[ignore = "requires installed Docker Compose; config resolution only, no engine"]
    fn installed_compose_replays_a_managed_file_for_only_one_service() {
        let temp = tempfile::tempdir().unwrap();
        let private = temp.path().join("secret");
        fs::write(&private, "fixture-secret-only-in-file").unwrap();
        let mut model =
            json!({"services":{"controller":{"image":"busybox"},"runner":{"image":"busybox"}}});
        mount_compose_file(
            &mut model,
            "controller",
            "/app/.env",
            "hub-managed-0",
            &private,
        )
        .unwrap();
        let plan = temp.path().join("compose.json");
        fs::write(&plan, serde_json::to_vec(&model).unwrap()).unwrap();
        let result = std::process::Command::new("docker")
            .current_dir(temp.path())
            .env("COMPOSE_DISABLE_ENV_FILE", "1")
            .args([
                "compose",
                "--project-name",
                "hub_fixture",
                "--env-file",
                "/dev/null",
                "-f",
            ])
            .arg(plan)
            .args(["config", "--format", "json"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let config: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            config["services"]["controller"]["secrets"][0]["target"],
            "/app/.env"
        );
        assert!(config["services"]["runner"].get("secrets").is_none());
        assert!(!String::from_utf8_lossy(&result.stdout).contains("fixture-secret-only-in-file"));
    }

    #[test]
    fn compose_model_delivers_literals_only_to_the_selected_member() {
        let members = BTreeMap::from([(
            "controller".into(),
            BTreeMap::from([("KEY".into(), "$VALUE\nline".into())]),
        )]);
        let model = json!({"services": {"controller":{"environment":{"OTHER":"ok"}},"runner":{}}});
        let startup = compose_model(&model, &members).unwrap();
        assert_eq!(
            startup["services"]["controller"]["environment"],
            json!({"OTHER":"ok","KEY":"$$VALUE\nline"})
        );
        assert_eq!(startup["services"]["runner"], model["services"]["runner"]);
        assert!(!model.to_string().contains("$VALUE"));
        assert!(compose_model(&startup, &members).is_err());
    }
}
