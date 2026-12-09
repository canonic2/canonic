//! Local Cargo installation with private staging for company-signed builds.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Result, run, signing};

/// Cargo writes to a private root in company mode. Only the verified
/// executable is renamed into bin, leaving Cargo's staging data behind.
pub fn install(
    cargo: &mut Command,
    prefix: &Path,
    binary: &str,
    extra: &[OsString],
    company_signed: bool,
) -> Result<PathBuf> {
    let installed = prefix.join("bin").join(binary);
    if !company_signed {
        run(cargo.arg("--root").arg(prefix).args(extra))?;
        return Ok(installed);
    }
    for arg in extra {
        let arg = arg.to_string_lossy();
        match arg.split('=').next().unwrap_or_default() {
            "--root" => {
                return Err(
                    "Use --prefix to select the company-signed installation directory".into(),
                );
            }
            "--target" => {
                return Err(
                    "Company-signed installation selects the native host target. Remove Cargo's --target argument".into(),
                );
            }
            _ => {}
        }
    }
    let signer = Signer::configured()?;
    stage_and_publish(&installed, |root, staged| {
        // Override Cargo's target defaults so the published CLI matches this host.
        run(cargo
            .args(["--target", "host-tuple", "--root"])
            .arg(root)
            .args(extra))?;
        if !fs::symlink_metadata(staged).is_ok_and(|entry| entry.is_file()) {
            return Err(format!(
                "Cargo did not stage a regular executable at {}",
                staged.display()
            ));
        }
        signer.sign_and_verify(staged)
    })?;
    Ok(installed)
}

fn stage_and_publish(
    installed: &Path,
    prepare: impl FnOnce(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let bin = installed.parent().expect("binary in bin directory");
    fs::create_dir_all(bin).map_err(|error| format!("cannot create {}: {error}", bin.display()))?;
    let stage = tempfile::Builder::new()
        .prefix(".canonic-install-")
        .tempdir_in(bin)
        .map_err(|error| format!("cannot stage in {}: {error}", bin.display()))?;
    let staged = stage
        .path()
        .join("bin")
        .join(installed.file_name().expect("binary name"));
    prepare(stage.path(), &staged)?;
    fs::rename(&staged, installed)
        .map_err(|error| format!("cannot publish {}: {error}", installed.display()))
}

enum Signer {
    Mac(MacSigner),
    Linux { public_key: PathBuf, key: String },
}

impl Signer {
    fn configured() -> Result<Self> {
        match std::env::consts::OS {
            "macos" => {
                let identity = std::env::var("CANONIC_MACOS_SIGNING_IDENTITY").unwrap_or_default();
                let keychain =
                    std::env::var_os("CANONIC_MACOS_SIGNING_KEYCHAIN").map(PathBuf::from);
                let fingerprint = std::env::var_os("CANONIC_MACOS_SIGNING_FINGERPRINT");
                Ok(Self::Mac(MacSigner::new(identity, keychain, fingerprint)?))
            }
            "linux" => {
                let (public_key, key) = signing::local_inputs()?;
                Ok(Self::Linux { public_key, key })
            }
            _ => Err("Company-signed local installation requires macOS or Linux".into()),
        }
    }

    fn sign_and_verify(&self, staged: &Path) -> Result<()> {
        match self {
            Self::Mac(signer) => {
                run(Command::new("/usr/bin/codesign")
                    .args(signer.sign_args())
                    .arg(staged))?;
                run(Command::new("/usr/bin/codesign")
                    .args(["--verify", "--strict", "-R", &signer.requirement()])
                    .arg(staged))
            }
            Self::Linux { public_key, key } => signing::sign_local(staged, public_key, key),
        }
    }
}

struct MacSigner {
    identity: String,
    pinned: Option<(PathBuf, String)>,
}

impl MacSigner {
    fn new(
        identity: String,
        keychain: Option<PathBuf>,
        fingerprint: Option<OsString>,
    ) -> Result<Self> {
        if !valid_identity(&identity) {
            return Err("Set CANONIC_MACOS_SIGNING_IDENTITY to the full Developer ID Application: Canonic Inc. (TEAMID) identity".into());
        }
        let pinned = match (keychain, fingerprint) {
            (None, None) => None,
            (Some(keychain), Some(fingerprint)) => {
                let fingerprint = fingerprint
                    .into_string()
                    .ok()
                    .filter(|value| {
                        value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    .ok_or("The macOS signing fingerprint must contain 40 hexadecimal digits")?;
                if !keychain.is_absolute() {
                    return Err("The macOS signing keychain must have an absolute path".into());
                }
                Some((keychain, fingerprint))
            }
            _ => {
                return Err(
                    "The macOS signing keychain and fingerprint must be set together".into(),
                );
            }
        };
        Ok(Self { identity, pinned })
    }

    fn sign_args(&self) -> Vec<&OsStr> {
        let (identity, keychain) = match &self.pinned {
            Some((keychain, fingerprint)) => (fingerprint.as_str(), Some(keychain)),
            None => (self.identity.as_str(), None),
        };
        let mut args = ["--force", "--sign", identity, "--timestamp=none"]
            .map(OsStr::new)
            .to_vec();
        if let Some(keychain) = keychain {
            args.extend([OsStr::new("--keychain"), keychain.as_os_str()]);
        }
        args
    }

    fn requirement(&self) -> String {
        let identity = &self.identity;
        let mut requirement = format!(
            "=anchor apple generic and certificate leaf[subject.CN] = \"{identity}\" \
             and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
        );
        if let Some((_, fingerprint)) = &self.pinned {
            requirement.push_str(" and certificate leaf = H\"");
            requirement.push_str(fingerprint);
            requirement.push('"');
        }
        requirement
    }
}

fn valid_identity(identity: &str) -> bool {
    identity
        .strip_prefix("Developer ID Application: Canonic Inc. (")
        .and_then(|value| value.strip_suffix(')'))
        .is_some_and(|team| {
            team.len() == 10
                && team
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn company_mode_requires_the_full_developer_id_application_name() {
        assert!(valid_identity(
            "Developer ID Application: Canonic Inc. (ABC123DE45)"
        ));
        for other in [
            "",
            "-",
            "Developer ID Application: Other Inc. (ABC123DE45)",
            "Apple Development: Canonic Inc. (ABC123DE45)",
        ] {
            assert!(!valid_identity(other));
        }
    }

    #[test]
    fn company_mode_pins_codesign_and_verification_only_when_configured() {
        let identity = "Developer ID Application: Canonic Inc. (ABC123DE45)";
        let direct = MacSigner::new(identity.into(), None, None).unwrap();
        assert_eq!(
            direct.sign_args(),
            ["--force", "--sign", identity, "--timestamp=none"]
        );
        assert!(!direct.requirement().contains("H\""));

        let keychain = PathBuf::from("/private/tmp/test signing.keychain-db");
        let fingerprint = "0123456789ABCDEF0123456789ABCDEF01234567";
        let pinned = MacSigner::new(
            identity.into(),
            Some(keychain.clone()),
            Some(fingerprint.into()),
        )
        .unwrap();
        assert_eq!(
            pinned.sign_args(),
            [
                "--force",
                "--sign",
                fingerprint,
                "--timestamp=none",
                "--keychain",
                keychain.to_str().unwrap(),
            ]
        );
        let requirement = pinned.requirement();
        assert!(requirement.contains(identity));
        assert!(requirement.ends_with(&format!("certificate leaf = H\"{fingerprint}\"")));

        for (keychain, fingerprint) in [
            (Some(keychain.clone()), None),
            (None, Some(fingerprint.into())),
            (Some(keychain), Some("anything".into())),
            (
                Some(PathBuf::from("relative.keychain")),
                Some(fingerprint.into()),
            ),
        ] {
            assert!(MacSigner::new(identity.into(), keychain, fingerprint).is_err());
        }
    }

    #[test]
    fn company_mode_refuses_forwarded_targets_before_building_or_replacing() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let installed = bin.join("fixture");
        fs::write(&installed, b"previous").unwrap();

        for extra in [
            vec!["--target".into(), "aarch64-unknown-linux-gnu".into()],
            vec!["--target=aarch64-unknown-linux-gnu".into()],
        ] {
            let mut cargo = Command::new(dir.path().join("unexpected-cargo"));
            let result = install(&mut cargo, dir.path(), "fixture", &extra, true);
            assert!(result.unwrap_err().contains("native host target"));
            assert_eq!(cargo.get_args().len(), 0);
            assert_eq!(fs::read(&installed).unwrap(), b"previous");
        }
    }

    #[test]
    fn rejected_staged_bytes_leave_the_installed_executable_intact() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("fixture");
        fs::write(&installed, b"previous").unwrap();

        let result = stage_and_publish(&installed, |_, staged| {
            fs::create_dir(staged.parent().unwrap()).unwrap();
            fs::write(staged, b"unverified").unwrap();
            Err("verification failed".into())
        });
        assert_eq!(result.unwrap_err(), "verification failed");
        assert_eq!(fs::read(&installed).unwrap(), b"previous");

        stage_and_publish(&installed, |_, staged| {
            fs::create_dir(staged.parent().unwrap()).unwrap();
            fs::write(staged, b"verified").unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"verified");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
