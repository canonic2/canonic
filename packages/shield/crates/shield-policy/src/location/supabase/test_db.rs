//! The bare pgTAP command on a reviewed legacy local Docker database.
use super::Observer;

#[cfg(unix)]
use std::{
    cell::{OnceCell, RefCell},
    collections::BTreeMap,
};

#[derive(Default)]
pub(in crate::location) struct Inspection {
    #[cfg(unix)]
    target: OnceCell<Option<local::Target>>,
    #[cfg(unix)]
    containers: RefCell<BTreeMap<String, bool>>,
}

impl Inspection {
    pub(in crate::location) fn verified(observer: &Observer, container: &str, path: &str) -> bool {
        #[cfg(unix)]
        {
            let Some(scope) = &observer.working_files else {
                return false;
            };
            let deadline = scope.docker_deadline();
            let inspection = &observer.supabase_test_db;
            inspection.observe(container, || {
                std::time::Instant::now() < deadline
                    && inspection
                        .target
                        .get_or_init(|| local::target(observer, path))
                        .as_ref()
                        .is_some_and(|target| target.verify(container, deadline))
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (observer, container, path);
            false
        }
    }

    #[cfg(unix)]
    fn observe(&self, container: &str, inspect: impl FnOnce() -> bool) -> bool {
        let mut containers = self.containers.borrow_mut();
        if let Some(&result) = containers.get(container) {
            return result;
        }
        let result = inspect();
        containers.insert(container.to_owned(), result);
        result
    }
}

#[cfg(unix)]
mod local {
    use super::Observer;
    use std::{
        env, fs,
        io::ErrorKind,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
    };

    const TARGET_OVERRIDES: &[&str] = &[
        "SUPABASE_STACK",
        "SUPABASE_EXPERIMENTAL_STACK",
        "SUPABASE_SERVICES_HOSTNAME",
        "SUPABASE_PROJECT_ID",
        "SUPABASE_PROJECT_REF",
        "SUPABASE_NETWORK_ID",
        "SUPABASE_INTERNAL_IMAGE_REGISTRY",
        "SUPABASE_DB_URL",
        "SUPABASE_LINKED",
        "SUPABASE_LOCAL",
        "SUPABASE_REMOTE",
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "CONTAINER_HOST",
        "CONTAINER_CONNECTION",
        "PGHOST",
        "PGHOSTADDR",
        "PGPORT",
        "PGSERVICE",
        "PGSERVICEFILE",
    ];

    pub(super) struct Target {
        socket: PathBuf,
        project_id: String,
        port: u16,
    }

    impl Target {
        pub(super) fn verify(&self, container: &str, deadline: std::time::Instant) -> bool {
            crate::docker::supabase::verified(
                &self.socket,
                container,
                &self.project_id,
                self.port,
                deadline,
            )
        }
    }

    pub(super) fn target(observer: &Observer, path: &str) -> Option<Target> {
        if super::super::supabase_arguments(observer)? != ["test", "db"]
            || !super::super::default_environment(observer, TARGET_OVERRIDES)
        {
            return None;
        }
        let scope = observer.working_files.as_ref()?;
        if scope.filesystem_unknown {
            return None;
        }
        let project = observer.observed(&observer.project, true)?;
        if observer.observed(&observer.cwd, true)? != project || project.to_str()?.contains(':') {
            return None;
        }
        let supabase = project.join("supabase");
        if observer.observed(&supabase, true)? != supabase
            || !super::super::default_configuration(&project, &supabase, TARGET_OVERRIDES).ok()?
        {
            return None;
        }
        let (project_id, port) = legacy_config(&supabase)?;
        let tests = supabase.join("tests");
        if observer.observed(&tests, true)? != tests
            || crate::location::protected_roots(Some(scope))
                .iter()
                .any(|path| tests.starts_with(path) || path.starts_with(&tests))
            || !contained_test_tree(&tests)?
        {
            return None;
        }
        if !has_no_podman_fallback(path)? {
            return None;
        }
        let socket = local_socket(scope.home.as_deref()?)?;
        Some(Target {
            socket,
            project_id,
            port,
        })
    }

    pub(super) fn has_no_podman_fallback(path: &str) -> Option<bool> {
        // Supabase can spawn Podman when Docker cannot start. That separate
        // engine's network does not share the verified Docker container.
        for (index, directory) in env::split_paths(path).enumerate() {
            if index >= 128 || !directory.is_absolute() {
                return None;
            }
            match fs::metadata(directory.join("podman")) {
                Ok(file) if file.is_file() && file.permissions().mode() & 0o111 != 0 => {
                    return Some(false);
                }
                Ok(_) => (),
                Err(error) if error.kind() == ErrorKind::NotFound => (),
                Err(_) => return None,
            }
        }
        Some(true)
    }

    fn legacy_config(supabase: &Path) -> Option<(String, u16)> {
        use super::super::{bounded_file, plain_file};
        let config = supabase.join("config.toml");
        if !plain_file(&config).ok()?
            || plain_file(&supabase.join("config.json")).ok()?
            || plain_file(&supabase.join("config.jsonc")).ok()?
        {
            return None;
        }
        let bytes = bounded_file(&config).ok()?;
        let document: toml_edit::DocumentMut = std::str::from_utf8(&bytes).ok()?.parse().ok()?;
        if let Some(experimental) = document.get("experimental")
            && experimental
                .as_table_like()?
                .get("stack")
                .is_some_and(|item| item.as_bool() != Some(false))
        {
            return None;
        }
        let id = document.get("project_id")?.as_str()?.to_owned();
        let port = document
            .get("db")?
            .as_table_like()?
            .get("port")?
            .as_integer()?;
        let port = u16::try_from(port).ok().filter(|port| *port != 0)?;
        Some((id, port))
    }

    fn contained_test_tree(root: &Path) -> Option<bool> {
        // pg_prove recursively reads the default mounted tree. Refuse links,
        // hard links and other entries whose effective contents are unverified.
        let mut directories = vec![root.to_path_buf()];
        let mut remaining = 4096usize;
        let mut has_test = false;
        while let Some(directory) = directories.pop() {
            for child in fs::read_dir(directory).ok()? {
                remaining = remaining.checked_sub(1)?;
                let child = child.ok()?;
                let path = child.path();
                if child.file_type().ok()?.is_dir() {
                    directories.push(path);
                } else {
                    if !super::super::existing_output(&path).ok()? {
                        return None;
                    }
                    has_test |= path
                        .extension()
                        .is_some_and(|ext| ext == "sql" || ext == "pg");
                }
            }
        }
        Some(has_test)
    }

    fn local_socket(home: &Path) -> Option<PathBuf> {
        use super::super::{bounded_file, plain_file};
        let config = home.join(".docker/config.json");
        if !plain_file(&config).ok()? {
            return Some("/var/run/docker.sock".into());
        }
        let config: serde_json::Value =
            serde_json::from_slice(&bounded_file(&config).ok()?).ok()?;
        match config
            .as_object()?
            .get("currentContext")
            .map(serde_json::Value::as_str)
        {
            None | Some(Some("" | "default")) => Some("/var/run/docker.sock".into()),
            Some(Some("desktop-linux")) => {
                let key = crate::policy::fingerprint(b"desktop-linux");
                let meta = home
                    .join(".docker/contexts/meta")
                    .join(key)
                    .join("meta.json");
                if !plain_file(&meta).ok()? {
                    return None;
                }
                let meta: serde_json::Value =
                    serde_json::from_slice(&bounded_file(&meta).ok()?).ok()?;
                let path = home.join(".docker/run/docker.sock");
                let url = format!("unix://{}", path.to_str()?);
                (meta.pointer("/Endpoints/docker/Host")?.as_str()? == url).then_some(path)
            }
            _ => None,
        }
    }

    #[cfg(test)]
    #[test]
    fn supabase_test_tree_requires_contained_regular_files() {
        let temp = assert_fs::TempDir::new().unwrap();
        let tests = temp.path().join("tests");
        fs::create_dir(&tests).unwrap();
        assert_eq!(contained_test_tree(&tests), Some(false));
        let sql = tests.join("sample.sql");
        fs::write(&sql, "select 1;").unwrap();
        assert_eq!(contained_test_tree(&tests), Some(true));
        let duplicate = tests.join("duplicate.sql");
        fs::hard_link(&sql, &duplicate).unwrap();
        assert_eq!(contained_test_tree(&tests), None);
        fs::remove_file(&duplicate).unwrap();
        std::os::unix::fs::symlink(&sql, &duplicate).unwrap();
        assert_eq!(contained_test_tree(&tests), None);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn supabase_podman_check_uses_the_supplied_search_path() {
        let empty = assert_fs::TempDir::new().unwrap();
        let occupied = assert_fs::TempDir::new().unwrap();
        let podman = occupied.path().join("podman");
        fs::write(&podman, "").unwrap();
        fs::set_permissions(&podman, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            local::has_no_podman_fallback(empty.path().to_str().unwrap()),
            Some(true)
        );
        assert_eq!(
            local::has_no_podman_fallback(occupied.path().to_str().unwrap()),
            Some(false)
        );
        for path in ["", ".", "relative/bin"] {
            assert_eq!(local::has_no_podman_fallback(path), None);
        }
    }

    #[test]
    fn supabase_inspection_deadline_is_shared_between_operation_scopes() {
        let scope = crate::location::WorkingFiles::default();
        let other = scope.clone();
        let deadline = scope.docker_deadline();
        assert_eq!(other.docker_deadline.get(), Some(&deadline));
        assert_eq!(other.docker_deadline(), deadline);
    }

    #[test]
    fn supabase_inspection_reuses_both_successes_and_failures_per_container() {
        let inspection = Inspection::default();
        for (container, verified) in [("first", true), ("second", false)] {
            assert_eq!(inspection.observe(container, || verified), verified);
            assert_eq!(
                inspection.observe(container, || panic!("repeated inspection")),
                verified
            );
        }
    }
}
