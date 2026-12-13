//! Local Cargo installation with private staging for company-signed builds.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{Result, run, signing, workspace_root};

/// Whether to apply the company signature. A configured signer is the default,
/// and only a host without one, or `--unsigned`, installs without it.
pub fn company_signed(requested: bool, unsigned: bool) -> Result<bool> {
    if requested && unsigned {
        return Err("Use either --company-signed or --unsigned".into());
    }
    if requested || unsigned {
        return Ok(requested);
    }
    let settings = workspace_root()?.join(".env");
    let settings = match fs::read_to_string(&settings) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("cannot read {}: {error}", settings.display())),
    };
    let configured = signer_configured(
        std::env::consts::OS,
        |name| std::env::var_os(name).is_some_and(|value| !value.is_empty()),
        &settings,
    )?;
    if !configured {
        println!("Company signing is not configured. Installing without the company signature.");
    }
    Ok(configured)
}

/// The environment can select a signer here. Signing settings in the
/// checkout's `.env` need its local installer, so they stop the install
/// instead of letting it continue unsigned.
fn signer_configured(
    os: &str,
    in_environment: impl Fn(&str) -> bool,
    settings: &str,
) -> Result<bool> {
    // The last setting alone verifies release candidates; it cannot sign.
    let (signer, family, verifies) = match os {
        "macos" => (
            "CANONIC_MACOS_SIGNING_IDENTITY",
            "CANONIC_MACOS_SIGNING_",
            "CANONIC_MACOS_SIGNING_FINGERPRINT",
        ),
        "linux" => (
            "CANONIC_LINUX_SIGNING_KEY",
            "CANONIC_LINUX_SIGNING_",
            "CANONIC_LINUX_SIGNING_PUBLIC_KEY",
        ),
        "windows" => (
            "CANONIC_WINDOWS_SIGNING_ACCOUNT",
            "CANONIC_WINDOWS_SIGNING_",
            "CANONIC_WINDOWS_SIGNING_PUBLISHER_ID",
        ),
        _ => return Ok(false),
    };
    // A partly configured Windows signer is selected too, then reports what is missing.
    let partial = [
        "CANONIC_WINDOWS_SIGNING_ENDPOINT",
        "CANONIC_WINDOWS_SIGNING_PROFILE",
    ];
    if in_environment(signer) || (os == "windows" && partial.into_iter().any(&in_environment)) {
        return Ok(true);
    }
    let in_settings = settings.lines().any(|line| {
        let Some((name, value)) = line.split_once('=') else {
            return false;
        };
        let name = name.trim();
        let name = name.strip_prefix("export ").unwrap_or(name).trim();
        let value = value.trim();
        let selects = name.starts_with(family) && name != verifies;
        selects && !matches!(value, "" | "\"\"" | "''") && !value.starts_with('#')
    });
    if in_settings {
        return Err("This checkout's .env configures company signing, which this command cannot open. Use the checkout's local installer, or pass --unsigned to install without the company signature".into());
    }
    Ok(false)
}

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
    replace(&staged, installed, &stage.path().join("previous"))
        .map_err(|error| format!("cannot publish {}: {error}", installed.display()))
}

/// Renames `staged` to `installed`. Windows can move a running executable
/// aside but not overwrite it, so there the old one goes to `previous`.
fn replace(staged: &Path, installed: &Path, previous: &Path) -> std::io::Result<()> {
    let aside = cfg!(windows) && installed.exists();
    if aside {
        fs::rename(installed, previous)?;
    }
    fs::rename(staged, installed).inspect_err(|_| {
        if aside {
            let _ = fs::rename(previous, installed);
        }
    })
}

enum Signer {
    Mac(MacSigner),
    Linux { public_key: PathBuf, key: String },
    Windows { script: PathBuf },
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
            "windows" => {
                let script = workspace_root()?.join("release/windows/signing.mjs");
                // Report missing settings or tools before the build.
                run(Command::new("node").arg(&script).arg("check"))?;
                Ok(Self::Windows { script })
            }
            _ => Err("Company-signed local installation requires macOS, Linux or Windows".into()),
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
            // The script also verifies the signature it adds.
            Self::Windows { script } => {
                run(Command::new("node").arg(script).arg("sign").arg(staged))
            }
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
        // Releases run under the hardened runtime, so local builds do too.
        let mut args = [
            "--force",
            "--sign",
            identity,
            "--options",
            "runtime",
            "--timestamp=none",
        ]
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
    fn configured_signing_is_the_default_and_never_becomes_unsigned() {
        assert!(company_signed(true, false).unwrap());
        assert!(!company_signed(false, true).unwrap());
        assert!(company_signed(true, true).is_err());

        let none = |_: &str| false;
        for (os, signer) in [
            ("macos", "CANONIC_MACOS_SIGNING_IDENTITY"),
            ("linux", "CANONIC_LINUX_SIGNING_KEY"),
            ("windows", "CANONIC_WINDOWS_SIGNING_ACCOUNT"),
            ("windows", "CANONIC_WINDOWS_SIGNING_PROFILE"),
        ] {
            assert!(signer_configured(os, |name| name == signer, "").unwrap());
            assert!(!signer_configured(os, none, "").unwrap());
            for line in [
                format!("{signer}=fixture"),
                format!("export {signer}='a b'"),
            ] {
                let error = signer_configured(os, none, &line).unwrap_err();
                assert!(error.contains("--unsigned"), "{error}");
            }
            let unset = format!("# {signer}=x\n{signer}=\n{signer}=\"\"\n{signer}= # later");
            assert!(!signer_configured(os, none, &unset).unwrap());
        }
        // These verify release candidates and cannot sign.
        let verify_only = "CANONIC_MACOS_SIGNING_FINGERPRINT=ab\n\
             CANONIC_LINUX_SIGNING_PUBLIC_KEY=/fixture.pem\n\
             CANONIC_WINDOWS_SIGNING_PUBLISHER_ID=1.2.3";
        for os in ["macos", "linux", "windows"] {
            assert!(!signer_configured(os, none, verify_only).unwrap());
        }
        assert!(!signer_configured("freebsd", |_| true, "").unwrap());
    }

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
            [
                "--force",
                "--sign",
                identity,
                "--options",
                "runtime",
                "--timestamp=none",
            ]
        );
        assert!(!direct.requirement().contains("H\""));

        let keychain = std::env::temp_dir().join("test signing.keychain-db");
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
                "--options",
                "runtime",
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
