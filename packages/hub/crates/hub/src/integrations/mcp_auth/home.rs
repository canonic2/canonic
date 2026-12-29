//! Locates Hub's per-user directory from the account's home and owns its
//! private layout. Debug builds accept test overrides; release builds do not.

use anyhow::{Context, Result, ensure};
#[cfg(any(unix, test))]
use std::fs;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// Test-owned replacements for host resources, read only in debug builds.
#[derive(Clone, Debug, Default)]
pub(crate) struct Overrides {
    /// Replaces `~/.hub/`.
    pub(crate) user_dir: Option<PathBuf>,
    /// `memory` selects an in-process credential store instead of the OS store.
    pub(crate) credential_store: Option<String>,
}

const VARIABLES: [&str; 2] = ["HUB_TEST_USER_DIR", "HUB_TEST_CREDENTIAL_STORE"];

impl Overrides {
    pub(crate) fn from_environment() -> Self {
        if !cfg!(debug_assertions) {
            return Self::default();
        }
        let path = |name: &str| std::env::var_os(name).map(PathBuf::from);
        Self {
            user_dir: path(VARIABLES[0]),
            credential_store: std::env::var(VARIABLES[1]).ok(),
        }
    }

    /// The variables a spawned manager needs to keep the same test resources.
    pub(crate) fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut pairs = Vec::new();
        let mut add = |name: &str, value: Option<OsString>| {
            if let Some(value) = value {
                pairs.push((name.into(), value));
            }
        };
        add(VARIABLES[0], self.user_dir.clone().map(Into::into));
        add(VARIABLES[1], self.credential_store.clone().map(Into::into));
        pairs
    }
}

/// `~/.hub/`, resolved from the account's home directory rather than `HOME`.
#[derive(Clone, Debug)]
pub(crate) struct Home {
    dir: PathBuf,
}

impl Home {
    pub(crate) fn locate(overrides: &Overrides) -> Result<Self> {
        if let Some(dir) = &overrides.user_dir {
            return Ok(Self {
                dir: canonic_supervisor_kit::endpoint::local_path(dir)?,
            });
        }
        Ok(Self {
            dir: canonic_supervisor_kit::endpoint::local_path(account_home()?.join(".hub"))?,
        })
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn settings(&self) -> PathBuf {
        self.dir.join("settings.yml")
    }

    pub(crate) fn records(&self) -> PathBuf {
        self.dir.join("state/mcp-auth")
    }

    pub(crate) fn run(&self) -> PathBuf {
        self.dir.join("run")
    }

    pub(crate) fn log(&self) -> PathBuf {
        self.dir.join("logs/manager.log")
    }

    /// Create a private directory below `~/.hub/`, refusing links and
    /// directories other users can open.
    #[cfg(unix)]
    pub(crate) fn private_dir(&self, path: &Path) -> Result<()> {
        ensure!(path.starts_with(&self.dir), "Path outside Hub's directory");
        let mut current = self
            .dir
            .parent()
            .context("Hub's directory has no parent")?
            .to_path_buf();
        let relative = path
            .strip_prefix(&current)
            .context("Path outside Hub's directory")?
            .to_path_buf();
        for part in relative.components() {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(meta) => {
                    ensure!(
                        meta.is_dir() && !meta.file_type().is_symlink(),
                        "{} must be a directory, not a link",
                        current.display()
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets a mode"))]
                    let mut builder = fs::DirBuilder::new();
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::DirBuilderExt;
                        builder.mode(0o700);
                    }
                    match builder.create(&current) {
                        Ok(()) => {}
                        // Another Hub process created it first; check it below.
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            let meta = fs::symlink_metadata(&current)?;
                            ensure!(
                                meta.is_dir() && !meta.file_type().is_symlink(),
                                "{} must be a directory, not a link",
                                current.display()
                            );
                        }
                        Err(error) => {
                            return Err(error)
                                .with_context(|| format!("Create {}", current.display()));
                        }
                    }
                }
                Err(error) => return Err(error.into()),
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                ensure!(
                    fs::metadata(&current)?
                        .permissions()
                        .mode()
                        .trailing_zeros()
                        >= 6,
                    "{} must be private to the user (mode 700)",
                    current.display()
                );
            }
        }
        Ok(())
    }

    #[cfg(windows)]
    pub(crate) fn private_dir(&self, path: &Path) -> Result<()> {
        use canonic_supervisor_kit::endpoint::Root;
        ensure!(path.starts_with(&self.dir), "Path outside Hub's directory");
        let parent = self.dir.parent().context("Hub's directory has no parent")?;
        let mut current = parent.to_path_buf();
        for part in path.strip_prefix(parent)?.components() {
            current.push(part);
            Root::explicit(&current)?
                .prepare()
                .with_context(|| format!("Prepare private directory {}", current.display()))?;
        }
        Ok(())
    }
}

/// The account's home directory, independent of `HOME`.
#[cfg(unix)]
pub(crate) fn account_home() -> Result<PathBuf> {
    let user = nix::unistd::User::from_uid(nix::unistd::geteuid())
        .context("Look up the user account")?
        .context("The user account has no entry")?;
    ensure!(
        user.dir.is_absolute(),
        "The user account has no home directory"
    );
    Ok(user.dir)
}

/// The user's profile directory, which Windows sets for every logon session.
#[cfg(not(unix))]
pub(crate) fn account_home() -> Result<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .context("The user profile directory is unknown")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_directories_are_created_with_owner_only_access() {
        let temp = assert_fs::TempDir::new().unwrap();
        let home = Home {
            dir: temp.path().join(".hub"),
        };
        home.private_dir(&home.records()).unwrap();
        assert!(home.records().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(home.records()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            fs::set_permissions(home.dir(), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(home.private_dir(&home.run()).is_err());
        }
        #[cfg(windows)]
        {
            use canonic_supervisor_kit::endpoint::Root;
            Root::explicit(home.dir()).unwrap().prepare().unwrap();
            Root::explicit(home.records()).unwrap().prepare().unwrap();
            let inherited = Home {
                dir: temp.path().join("inherited"),
            };
            fs::create_dir(inherited.dir()).unwrap();
            assert!(inherited.private_dir(&inherited.run()).is_err());
            assert!(!inherited.run().exists());
        }
    }

    #[test]
    fn overrides_pass_to_a_spawned_manager() {
        let overrides = Overrides {
            user_dir: Some("/acme/.hub".into()),
            credential_store: Some("memory".into()),
        };
        let names: Vec<_> = overrides
            .environment()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["HUB_TEST_USER_DIR", "HUB_TEST_CREDENTIAL_STORE"]);
    }
}
