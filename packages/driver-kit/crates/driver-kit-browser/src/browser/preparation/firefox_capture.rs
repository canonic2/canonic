//! Versioned source correction of the pinned Linux Firefox native screencast.
//! Never rewrites a published installation or the shared Playwright package.

use super::{Artifact, Path, Result, archive, fs};
use crate::error::Error;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

pub(super) const ARTIFACT: &str = "firefox-1555-ubuntu24-x64-linux-capture-v1";
pub(super) const ARTIFACT_UBUNTU22: &str = "firefox-1555-ubuntu22-x64-linux-capture-v1";
// Change the artifact IDs, cache namespace and reported recipe when changing
// these bytes. Receipts also bind the exact recipe so old caches cannot attest
// newer geometry even if a future edit misses that version bump.
pub(super) fn recipe_sha256() -> String {
    crate::hex::encode(&Sha256::digest(include_bytes!("firefox_capture.js")))
}
/// Each patched archive's exact omni.ja. Both carry the same juggler source.
const OMNI_SHA: [(&str, &str); 2] = [
    (
        ARTIFACT,
        "f975f204199e40fcb5a7545b44b90ca4e365c1344825c0a2248d1556b35951a3",
    ),
    (
        ARTIFACT_UBUNTU22,
        "dc56f2ecbed1e05a8d927259359163ee1bc63b0ca5a576ff3a77b26b41308a72",
    ),
];
const REGISTRY_SHA: &str = "78bad814f50ea862be2d37c68b37ed4327f48e00b2e289e27da97b804f1b4e4f";

/// Whether preparation applies this recipe to the artifact.
pub(super) fn patches(artifact: &Artifact) -> bool {
    OMNI_SHA.iter().any(|(id, _)| *id == artifact.id)
}
const ENTRY: &str = "chrome/juggler/content/TargetRegistry.js";
const CALL: &str = "    this._screencastId = screencastService.startScreencast(screencastClient, docShell, width, height, quality || 90, viewport.width, viewport.height, devicePixelRatio * rect.top);\n";

fn invalid() -> Error {
    Error::new(
        "BUNDLE_CHECKSUM",
        "Linux Firefox capture recipe input differs from its pinned identity",
    )
}

pub(super) fn apply(root: &Path, artifact: &Artifact) -> Result<()> {
    match OMNI_SHA.iter().find(|(id, _)| *id == artifact.id) {
        Some((_, omni_sha)) => rewrite(&root.join("firefox/omni.ja"), omni_sha, REGISTRY_SHA),
        None => Ok(()),
    }
}

fn rewrite(path: &Path, omni_sha: &str, registry_sha: &str) -> Result<()> {
    if archive::digest(path)? != omni_sha {
        return Err(invalid());
    }
    let mut input =
        zip::ZipArchive::new(fs::File::open(path).map_err(archive::io)?).map_err(|_| invalid())?;
    if input.len() > 100_000 {
        return Err(invalid());
    }
    let mut registry = Vec::new();
    let mut matches = 0;
    for index in 0..input.len() {
        let mut entry = input.by_index(index).map_err(|_| invalid())?;
        if entry.name().map_err(|_| invalid())?.as_ref() == ENTRY {
            matches += 1;
            if matches != 1 || entry.size() > 1024 * 1024 {
                return Err(invalid());
            }
            entry.read_to_end(&mut registry).map_err(archive::io)?;
        }
    }
    if matches != 1 || crate::hex::encode(&Sha256::digest(&registry)) != registry_sha {
        return Err(invalid());
    }
    let source = std::str::from_utf8(&registry).map_err(|_| invalid())?;
    if source.matches(CALL).count() != 1 {
        return Err(invalid());
    }
    let modified = source.replacen(CALL, include_str!("firefox_capture.js"), 1);
    let replacement = path.with_extension("capture-v1.partial");
    let output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&replacement)
        .map_err(archive::io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        output
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(archive::io)?;
    }
    let mut output = zip::ZipWriter::new(output);
    output
        .set_raw_comment(input.comment().into())
        .map_err(|_| invalid())?;
    for index in 0..input.len() {
        let entry = input.by_index(index).map_err(|_| invalid())?;
        if entry.name().map_err(|_| invalid())?.as_ref() == ENTRY {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(entry.compression())
                .unix_permissions(entry.unix_mode().unwrap_or(0o644));
            output.start_file(ENTRY, options).map_err(|_| invalid())?;
            output.write_all(modified.as_bytes()).map_err(archive::io)?;
        } else {
            output.raw_copy_file(entry).map_err(|_| invalid())?;
        }
    }
    let output = output.finish().map_err(|_| invalid())?;
    crate::artifacts::sync(&output).map_err(archive::io)?;
    drop(output);
    drop(input);
    fs::rename(replacement, path).map_err(archive::io)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_requires_exact_input_and_is_sealed_against_later_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("contents");
        crate::artifacts::directory(&root).unwrap();
        let path = root.join("omni.ja");
        let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        zip.start_file(ENTRY, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(CALL.as_bytes()).unwrap();
        zip.start_file("license.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"unchanged license").unwrap();
        zip.finish().unwrap();
        let digest = archive::digest(&path).unwrap();
        let registry = crate::hex::encode(&Sha256::digest(CALL.as_bytes()));
        assert!(rewrite(&path, "wrong", &registry).is_err());
        assert!(rewrite(&path, &digest, "wrong").is_err());
        assert_eq!(archive::digest(&path).unwrap(), digest);
        rewrite(&path, &digest, &registry).unwrap();
        let mut zip = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
        let mut license = String::new();
        zip.by_name("license.txt")
            .unwrap()
            .read_to_string(&mut license)
            .unwrap();
        assert_eq!(license, "unchanged license");
        let mut source = String::new();
        zip.by_name(ENTRY)
            .unwrap()
            .read_to_string(&mut source)
            .unwrap();
        assert_eq!(source, include_str!("firefox_capture.js"));
        drop(zip);
        assert!(rewrite(&path, &digest, &registry).is_err());
        let artifact = Artifact {
            id: ARTIFACT,
            url: "https://example.com/firefox.zip",
            sha256: "input",
            bytes: 1,
            directory: "test",
            entry: "omni.ja",
            entry_sha256: None,
            zip: true,
            license: "MPL-2.0",
        };
        archive::seal(&root, &artifact).unwrap();
        archive::verify_install(&root, &artifact).unwrap();
        let receipt = root.join("verified.json");
        let verified = fs::read(&receipt).unwrap();
        let mut record: serde_json::Value = serde_json::from_slice(&verified).unwrap();
        record["recipeSha256"] = serde_json::json!("older recipe");
        fs::write(&receipt, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(archive::verify_install(&root, &artifact).is_err());
        fs::write(&receipt, &verified).unwrap();
        archive::verify_install(&root, &artifact).unwrap();
        fs::write(&path, b"altered after sealing").unwrap();
        assert!(archive::verify_install(&root, &artifact).is_err());
    }
}
