//! The password managers setup can use, and which are on this computer.

use crate::Error;
use std::{env::consts::EXE_SUFFIX, ffi::OsStr, path::Path};

/// What the credential store is called on this platform.
pub(crate) const STORE: &str = if cfg!(target_os = "macos") {
    "Keychain"
} else if cfg!(windows) {
    "Credential Manager"
} else {
    "the system keyring"
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Manager {
    OnePassword,
    Bitwarden,
    LastPass,
    Dashlane,
    ProtonPass,
    NordPass,
}

impl Manager {
    const ALL: [Self; 6] = [
        Self::OnePassword,
        Self::Bitwarden,
        Self::LastPass,
        Self::Dashlane,
        Self::ProtonPass,
        Self::NordPass,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OnePassword => "1Password",
            Self::Bitwarden => "Bitwarden",
            Self::LastPass => "LastPass",
            Self::Dashlane => "Dashlane",
            Self::ProtonPass => "Proton Pass",
            Self::NordPass => "NordPass",
        }
    }

    /// The command line tool that reads from this manager.
    pub(crate) fn program(self) -> &'static str {
        match self {
            Self::OnePassword => "op",
            Self::Bitwarden => "bw",
            Self::LastPass => "lpass",
            Self::Dashlane => "dcli",
            Self::ProtonPass => "pass-cli",
            Self::NordPass => "np",
        }
    }

    /// Explain a failed read, from the provider's stable code.
    pub(crate) fn failure(self, code: &str) -> Error {
        let (label, program) = (self.label(), self.program());
        Error::Source(match code {
            "secret_provider_timeout" => format!("{label} didn't answer in time"),
            "secret_reference" | "secret_provider_config" => {
                format!("{label} has no login with a username and password under that ID")
            }
            "secret_store_locked" => format!("unlock {STORE} and try again"),
            _ if self == Self::OnePassword => format!(
                "{label}'s `{program}` tool failed; sign in to {label}, turn on its command line \
                 integration under Settings > Developer, and try again"
            ),
            _ if self == Self::Bitwarden => format!(
                "{label} is locked or its `{program}` tool failed; add the login again to enter a \
                 new session key"
            ),
            _ => format!("{label}'s `{program}` tool failed; sign in to it and try again"),
        })
    }
}

/// A password manager found on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tool {
    pub(crate) manager: Manager,
    /// Absolute path of its command line tool.
    pub(crate) program: String,
}

/// Find each manager's tool in the folders of `path`, a `PATH` variable. The
/// person sees the path before approving it.
pub(crate) fn installed(path: Option<&OsStr>) -> Vec<Tool> {
    let folders: Vec<_> = std::env::split_paths(path.unwrap_or_default()).collect();
    Manager::ALL
        .into_iter()
        .filter_map(|manager| {
            let file = format!("{}{EXE_SUFFIX}", manager.program());
            folders
                .iter()
                // A relative folder would mean something else in each project.
                .filter(|folder| folder.is_absolute())
                .map(|folder| folder.join(&file))
                .find(|program| runnable(program))
                .and_then(|program| program.into_os_string().into_string().ok())
                .map(|program| Tool { manager, program })
        })
        .collect()
}

#[cfg(unix)]
fn runnable(program: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    program
        .metadata()
        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn runnable(program: &Path) -> bool {
    program.is_file()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn only_runnable_tools_in_absolute_folders_are_found() {
        let root = tempfile::tempdir().unwrap();
        let folder = |name: &str| root.path().join(name);
        for (place, mode) in [("first", 0o600), ("second", 0o700)] {
            fs::create_dir(folder(place)).unwrap();
            let tool = folder(place).join("op");
            fs::write(&tool, "").unwrap();
            fs::set_permissions(&tool, fs::Permissions::from_mode(mode)).unwrap();
        }
        let path = std::env::join_paths([folder("first"), "tools".into(), folder("second")]);
        let found = installed(Some(&path.unwrap()));
        assert_eq!(
            found,
            [Tool {
                manager: Manager::OnePassword,
                program: folder("second").join("op").to_str().unwrap().to_owned(),
            }]
        );
        assert_eq!(installed(None), []);
    }
}
