//! `cargo xtask linux-sign`: sign a verified GNU/Linux archive with Cosign
//! and check signatures against the trusted public key.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::Value;

use crate::archive::{digest, lower_hex};
use crate::process::{describe, output, wait_until};
use crate::{Result, workspace_root};

pub fn bundle_path(artifact: &Path) -> PathBuf {
    let name = artifact
        .file_name()
        .expect("artifact name")
        .to_string_lossy();
    artifact.with_file_name(format!("{name}.sigstore.json"))
}

/// Whether Cosign's `version --json` report is 3.1.3 or newer.
fn supported_cosign(report: &str) -> bool {
    let version = serde_json::from_str::<Value>(report)
        .ok()
        .and_then(|value| value["gitVersion"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let pattern =
        Regex::new(r"^v?(\d+)\.(\d+)\.(\d+)(?:\+[\w.-]+)?$").expect("valid version pattern");
    pattern.captures(&version).is_some_and(|parts| {
        let number = |index: usize| parts[index].parse::<u64>().unwrap_or(0);
        (number(1), number(2), number(3)) >= (3, 1, 3)
    })
}

/// The checkout's ignored signing settings: `key`, and `public_key`
/// relative to the file.
const SETTINGS: &str = ".canonic/.release/linux-signing.json";

/// The public key file and signing key reference: each from its environment
/// variable, or else from `settings` when that file exists.
fn configured(settings: &Path) -> Result<(Option<PathBuf>, Option<String>)> {
    let mut public_key = std::env::var_os("CANONIC_LINUX_SIGNING_PUBLIC_KEY")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let mut signing_key = std::env::var("CANONIC_LINUX_SIGNING_KEY")
        .ok()
        .filter(|key| !key.is_empty());
    if (public_key.is_none() || signing_key.is_none()) && settings.is_file() {
        let text = fs::read_to_string(settings)
            .map_err(|error| format!("cannot read {}: {error}", settings.display()))?;
        let values: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid {}: {error}", settings.display()))?;
        let folder = settings.parent().unwrap_or(Path::new("."));
        public_key =
            public_key.or_else(|| values["public_key"].as_str().map(|path| folder.join(path)));
        signing_key = signing_key.or_else(|| values["key"].as_str().map(str::to_owned));
    }
    Ok((public_key, signing_key))
}

/// The trusted public key and, when signing, the signing key reference.
fn signing_inputs(sign: bool) -> Result<(PathBuf, Option<String>)> {
    let missing = "Install Cosign 3.1.3 or newer and put it on PATH";
    let report = output(Command::new("cosign").args(["version", "--json"]))
        .map_err(|_| missing.to_owned())?;
    if !supported_cosign(&report) {
        return Err(missing.into());
    }
    let (public_key, signing_key) = configured(&workspace_root()?.join(SETTINGS))?;
    let public_key = public_key.filter(|path| path.is_file()).ok_or(
        "Set CANONIC_LINUX_SIGNING_PUBLIC_KEY, or public_key in .canonic/.release/linux-signing.json, \
         to the trusted public key file",
    )?;
    if sign && signing_key.is_none() {
        return Err(
            "Set CANONIC_LINUX_SIGNING_KEY, or key in .canonic/.release/linux-signing.json, \
             to the company signing key reference"
                .into(),
        );
    }
    let public_key = public_key
        .canonicalize()
        .map_err(|error| format!("cannot resolve the public key: {error}"))?;
    Ok((public_key, signing_key))
}

/// Checks that Cosign and both signing settings are ready to sign.
pub fn check() -> Result<()> {
    signing_inputs(true).map(drop)
}

fn cosign(arguments: &[&std::ffi::OsStr]) -> Result<()> {
    let action = arguments[0].to_string_lossy().into_owned();
    let mut command = Command::new("cosign");
    command.args(arguments).stdin(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", describe(&command)))?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let status = wait_until(&mut child, deadline, &format!("Cosign {action}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Cosign {action} failed ({status})"))
    }
}

fn verify_signature(artifact: &Path, bundle: &Path, public_key: &Path) -> Result<()> {
    if !bundle.is_file() {
        let name = artifact.file_name().unwrap_or_default().to_string_lossy();
        return Err(format!("Missing signature bundle for {name}"));
    }
    cosign(&[
        "verify-blob".as_ref(),
        "--key".as_ref(),
        public_key.as_os_str(),
        "--bundle".as_ref(),
        bundle.as_os_str(),
        "--insecure-ignore-tlog=true".as_ref(),
        artifact.as_os_str(),
    ])
}

/// Signs `artifact` when it still has `expected` as its SHA-256, staging a
/// copy so the bundle names exactly the verified bytes.
pub fn sign_artifact(artifact: &Path, expected: &str) -> Result<PathBuf> {
    let name = artifact
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if !lower_hex(expected, 64) || digest(artifact)? != expected {
        return Err(format!("{name} does not match the verified SHA-256"));
    }
    let (public_key, signing_key) = signing_inputs(true)?;
    let signing_key = signing_key.expect("signing inputs require the key");
    let bundle = bundle_path(artifact);
    if bundle.exists() {
        verify_signature(artifact, &bundle, &public_key)?;
        return Ok(bundle);
    }
    let parent = artifact
        .parent()
        .ok_or("the artifact needs a parent folder")?;
    let staging = tempfile::Builder::new()
        .prefix(".cosign-")
        .tempdir_in(parent)
        .map_err(|error| format!("cannot create a staging folder: {error}"))?;
    let staged = staging.path().join(&name);
    fs::copy(artifact, &staged).map_err(|error| format!("cannot stage {name}: {error}"))?;
    if digest(&staged)? != expected {
        return Err(format!("{name} changed before signing"));
    }
    let pending = bundle_path(&staged);
    cosign(&[
        "sign-blob".as_ref(),
        "--key".as_ref(),
        signing_key.as_ref(),
        "--bundle".as_ref(),
        pending.as_os_str(),
        "--use-signing-config=false".as_ref(),
        "--tlog-upload=false".as_ref(),
        staged.as_os_str(),
    ])?;
    verify_signature(&staged, &pending, &public_key)?;
    if digest(artifact)? != expected {
        return Err(format!("{name} changed during signing"));
    }
    fs::hard_link(&pending, &bundle)
        .map_err(|error| format!("cannot publish the signature bundle: {error}"))?;
    Ok(bundle)
}

pub const USAGE: &str = "\
  linux-sign check | sign ARCHIVE --sha256 DIGEST | verify ARCHIVE
      Check the Cosign setup, sign a verified .tar.gz archive whose
      SHA-256 matches DIGEST, or verify its signature bundle.";

/// `cargo xtask linux-sign ...`.
pub fn main(positional: &[String], values: &crate::Options) -> Result<()> {
    let artifact = || -> Result<PathBuf> {
        let path = positional
            .get(1)
            .ok_or_else(|| format!("Supply a Linux release archive\n\n{USAGE}"))?;
        Path::new(path)
            .canonicalize()
            .map_err(|error| format!("cannot resolve {path}: {error}"))
    };
    match positional.first().map(String::as_str) {
        Some("check") if positional.len() == 1 && values.get("sha256").is_none() => check(),
        Some("verify") if values.get("sha256").is_none() => {
            let artifact = artifact()?;
            let (public_key, _) = signing_inputs(false)?;
            verify_signature(&artifact, &bundle_path(&artifact), &public_key)
        }
        Some("sign") => {
            let artifact = artifact()?;
            let expected = values.get("sha256");
            let Some(expected) =
                expected.filter(|_| artifact.to_string_lossy().ends_with(".tar.gz"))
            else {
                return Err(format!(
                    "Supply a .tar.gz archive and its verified --sha256\n\n{USAGE}"
                ));
            };
            let bundle = sign_artifact(&artifact, expected)?;
            let (name, bundle) = (
                artifact.file_name().unwrap_or_default().to_string_lossy(),
                bundle.file_name().unwrap_or_default().to_string_lossy(),
            );
            println!("Signed {name}: {bundle}");
            Ok(())
        }
        _ => Err(format!(
            "unknown or incomplete linux-sign action\n\n{USAGE}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_cosign_3_1_3_or_newer() {
        assert!(supported_cosign(r#"{"gitVersion": "v3.1.3"}"#));
        assert!(supported_cosign(r#"{"gitVersion": "3.2.0+acme.1"}"#));
        assert!(!supported_cosign(r#"{"gitVersion": "v3.1.2"}"#));
        assert!(!supported_cosign(r#"{"gitVersion": "v3.1"}"#));
        assert!(!supported_cosign("not json"));
    }

    #[test]
    fn changed_bytes_are_refused_before_cosign_runs() {
        let root = tempfile::tempdir().unwrap();
        let artifact = root.path().join("shield.tar.gz");
        fs::write(&artifact, b"verified archive bytes").unwrap();
        let verified = digest(&artifact).unwrap();
        fs::write(&artifact, b"replacement bytes").unwrap();
        let error = sign_artifact(&artifact, &verified).unwrap_err();
        assert!(
            error.contains("does not match the verified SHA-256"),
            "{error}"
        );
        assert!(
            sign_artifact(&artifact, "not-a-digest")
                .unwrap_err()
                .contains("verified SHA-256")
        );
        assert!(!bundle_path(&artifact).exists());
    }
}
