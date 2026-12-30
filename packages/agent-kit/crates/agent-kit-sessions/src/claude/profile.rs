//! Private Claude Code profiles rooted in a host-selected directory.
use super::ClaudeCode;
use crate::Connection;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tempfile::TempDir;

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum ProfileError {
    #[error("private profile directory unavailable")]
    Directory,
    #[error("cannot create a private provider profile")]
    Create,
    #[error("cannot prepare private Claude Code executable")]
    Launch,
    #[error("private Claude Code login did not complete")]
    Login,
    #[error("Claude Code could not use macOS Keychain")]
    Keychain,
    #[error("private Claude Code profiles require a Unix host")]
    Unsupported,
}

type Result<T> = std::result::Result<T, ProfileError>;

/// Drop removes the directory. Credentials held by the OS are managed by the CLI.
pub struct PendingProfile {
    id: String,
    directory: TempDir,
}

impl PendingProfile {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    /// Retain the profile directory after recording its ID in the application.
    pub fn keep(self) {
        let _ = self.directory.keep();
    }
}

fn private_dir(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(|_| ProfileError::Directory)?;
    if !meta.is_dir() {
        return Err(ProfileError::Directory);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(ProfileError::Directory);
        }
    }
    Ok(())
}

pub(super) fn validate(path: &Path) -> Result<()> {
    private_dir(path.parent().ok_or(ProfileError::Directory)?)?;
    private_dir(path)?;
    private_dir(&path.join("config"))?;
    private_dir(&path.join("tmp"))
}

fn directory(base: &Path, id: &str) -> Result<PathBuf> {
    if !base.is_absolute() || id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ProfileError::Directory);
    }
    let path = base.join(id);
    validate(&path)?;
    Ok(path)
}

fn create(base: &Path) -> Result<PendingProfile> {
    if !base.is_absolute() {
        return Err(ProfileError::Directory);
    }
    let mut dir = fs::DirBuilder::new();
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        dir.mode(0o700);
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    dir.recursive(true)
        .create(base)
        .map_err(|_| ProfileError::Create)?;
    private_dir(base)?;
    let id = format!(
        "{}{}",
        crate::random_id().map_err(|_| ProfileError::Create)?,
        crate::random_id().map_err(|_| ProfileError::Create)?
    );
    let directory = builder
        .prefix(&id)
        .rand_bytes(0)
        .tempdir_in(base)
        .map_err(|_| ProfileError::Create)?;
    for name in ["config", "tmp"] {
        dir.recursive(false)
            .create(directory.path().join(name))
            .map_err(|_| ProfileError::Create)?;
    }
    Ok(PendingProfile { id, directory })
}

fn environment(kind: Connection, path: &Path) -> Result<Vec<(&'static str, OsString)>> {
    let mut vars: Vec<(&'static str, OsString)> = vec![
        ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin".into()),
        ("LANG", "en_US.UTF-8".into()),
        ("CLAUDE_CONFIG_DIR", path.join("config").into()),
        ("TMPDIR", path.join("tmp").into()),
        // Claude Code uses its own temporary root for native tool output.
        ("CLAUDE_CODE_TMPDIR", path.join("tmp").into()),
        ("XDG_CONFIG_HOME", path.join(".config").into()),
        ("XDG_DATA_HOME", path.join(".local/share").into()),
        ("XDG_CACHE_HOME", path.join(".cache").into()),
        ("XDG_STATE_HOME", path.join(".local/state").into()),
        ("DISABLE_UPDATES", "1".into()),
        ("DISABLE_AUTOUPDATER", "1".into()),
        ("DISABLE_TELEMETRY", "1".into()),
        ("DISABLE_ERROR_REPORTING", "1".into()),
        ("CLAUDE_CODE_SAFE_MODE", "1".into()),
    ];
    match kind {
        Connection::Claude => {}
        Connection::Bedrock => vars.extend([
            ("CLAUDE_CODE_USE_BEDROCK", "1".into()),
            ("AWS_EC2_METADATA_DISABLED", "true".into()),
        ]),
        Connection::Vertex => vars.push(("CLAUDE_CODE_USE_VERTEX", "1".into())),
        Connection::Foundry => vars.push(("CLAUDE_CODE_USE_FOUNDRY", "1".into())),
        _ => return Err(ProfileError::Launch),
    }
    // Only first-party accounts need the effective OS identity to reach the login Keychain.
    #[cfg(target_os = "macos")]
    if kind == Connection::Claude {
        use nix::unistd::{Uid, User};
        let user = User::from_uid(Uid::effective())
            .ok()
            .flatten()
            .filter(|u| u.dir.is_absolute() && !u.name.is_empty())
            .ok_or(ProfileError::Launch)?;
        vars.extend([
            ("HOME", user.dir.into()),
            ("USER", user.name.clone().into()),
            ("LOGNAME", user.name.into()),
            ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
        ]);
        return Ok(vars);
    }
    vars.push(("HOME", path.into()));
    Ok(vars)
}

impl ClaudeCode {
    /// Bind a previously enrolled profile. Supply an absolute, trusted private
    /// root and a dedicated executable that provisions its own cloud account.
    /// No caller environment is inherited.
    ///
    /// # Errors
    /// Rejects non-Unix hosts, invalid directories and incompatible providers.
    pub fn from_profile(
        connection: Connection,
        executable: &Path,
        root: &Path,
        id: &str,
    ) -> Result<Self> {
        if !cfg!(unix) {
            return Err(ProfileError::Unsupported);
        }
        let profile = directory(root, id)?;
        if !executable.is_absolute() || !executable.is_file() {
            return Err(ProfileError::Launch);
        }
        Ok(Self {
            executable: executable
                .canonicalize()
                .map_err(|_| ProfileError::Launch)?,
            connection,
            vars: environment(connection, &profile)?,
            profile: Some(profile),
            account: Mutex::new(None),
        })
    }

    /// Enroll a new isolated profile. First-party login uses the caller's
    /// terminal. Cloud launchers supply their own credentials at invocation.
    ///
    /// # Errors
    /// Rejects failed logins and macOS plaintext credential fallback. An
    /// unsuccessful enrollment discards only the newly created profile.
    pub async fn enroll(
        connection: Connection,
        executable: &Path,
        root: &Path,
    ) -> Result<PendingProfile> {
        if !cfg!(unix) {
            return Err(ProfileError::Unsupported);
        }
        if connection.endpoint().is_some() {
            return Err(ProfileError::Launch);
        }
        let pending = create(root)?;
        let cli = Self::from_profile(connection, executable, root, pending.id())?;
        if connection == Connection::Claude {
            let status = cli
                .base_command(pending.directory.path())
                .map_err(|_| ProfileError::Launch)?
                .args(["auth", "login"])
                .status()
                .await
                .map_err(|_| ProfileError::Launch)?;
            #[cfg(target_os = "macos")]
            if pending
                .directory
                .path()
                .join("config/.credentials.json")
                .try_exists()
                .unwrap_or(true)
            {
                return Err(ProfileError::Keychain);
            }
            if !status.success() {
                return Err(ProfileError::Login);
            }
        }
        cli.check_login().await.map_err(|_| ProfileError::Login)?;
        Ok(pending)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn unsuccessful_enrollment_discards_the_new_directory() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("profiles");
        let bin = temp.path().join("fixture");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        fs::write(&bin, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let enroll = || rt.block_on(ClaudeCode::enroll(Connection::Claude, &bin, &root));
        assert!(matches!(enroll(), Err(ProfileError::Login)));
        assert!(fs::read_dir(&root).unwrap().next().is_none());
        #[cfg(target_os = "macos")]
        {
            fs::write(
                &bin,
                "#!/bin/sh\n: > \"$CLAUDE_CONFIG_DIR/.credentials.json\"\n",
            )
            .unwrap();
            assert!(matches!(enroll(), Err(ProfileError::Keychain)));
            assert!(fs::read_dir(&root).unwrap().next().is_none());
        }
    }

    #[test]
    fn private_cloud_profiles_keep_separate_homes_and_recheck_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("cloud team's profiles");
        let pending = create(&root).unwrap();
        let path = pending.directory.path().to_owned();
        for kind in [Connection::Bedrock, Connection::Foundry, Connection::Vertex] {
            let cli =
                ClaudeCode::from_profile(kind, Path::new("/bin/sh"), &root, pending.id()).unwrap();
            let mut command = cli.base_command(&path).unwrap();
            let status = command
                .as_std_mut()
                .args([
                    "-c",
                    r#"test "$HOME" = "$1" &&
                    test "$CLAUDE_CONFIG_DIR" = "$1/config" &&
                    test "$TMPDIR" = "$1/tmp" &&
                    test "$CLAUDE_CODE_TMPDIR" = "$TMPDIR" &&
                    test -z "$USER$LOGNAME""#,
                    "fixture",
                ])
                .arg(&path)
                .status()
                .unwrap();
            assert!(status.success());
        }
        let cli = ClaudeCode::from_profile(
            Connection::Bedrock,
            Path::new("/bin/sh"),
            &root,
            pending.id(),
        )
        .unwrap();
        fs::remove_dir(path.join("tmp")).unwrap();
        std::os::unix::fs::symlink(temp.path(), path.join("tmp")).unwrap();
        assert!(cli.command(&root).is_err());
        drop(pending);
        assert!(!path.exists());
    }
}
