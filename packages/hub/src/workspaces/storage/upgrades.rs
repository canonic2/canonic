//! Supported-format admission and diagnostics before storage decodes the registry.

use super::{Error, Format, Result, VERSION, decode};
use std::path::Path;

/// Decode the format selector without granting authority to rewrite state.
/// Formats 8 through 18 retain their checksum codecs; the storage owner
/// publishes their conversion under the existing project writer lease.
pub(super) fn format(root: &Path, bytes: &[u8]) -> Result<Format> {
    let header: serde_json::Value = decode(bytes)?;
    let version = header["version"].as_u64().ok_or_else(|| {
        Error::new(
            "corrupt_state",
            "project state format version is missing or invalid",
        )
    })?;
    match version {
        version if (8..=u64::from(VERSION)).contains(&version) => current(bytes),
        // Earlier schemas have no verified converter. Preserve their bytes.
        _ => Err(version_error(root, version)),
    }
}

fn version_error(root: &Path, observed: u64) -> Error {
    let command = crate::workspaces::project::command(root, "doctor");
    let (reason, recovery) = if observed < u64::from(VERSION) {
        (
            "migration_unavailable",
            format!(
                "Automatic migration from format {observed} to {VERSION} is not implemented in this build. Restore the Hub executable that last opened this project, then run `{command}` to inspect the preserved state; conversion requires a build implementing that migration."
            ),
        )
    } else {
        (
            "newer_format",
            format!(
                "Install the Hub build that wrote format {observed}, or a newer build that supports it, then run `{command}`; this build cannot read or downgrade that format."
            ),
        )
    };
    let mut error = Error::new(
        "state_version",
        format!(
            "project state at {} has format {observed}; this build reads format {VERSION}. Preserve this directory. {recovery}",
            root.display()
        ),
    );
    error.context = [
        ("path".into(), serde_json::json!(root)),
        ("observed_version".into(), observed.into()),
        ("supported_version".into(), VERSION.into()),
        ("reason".into(), reason.into()),
        ("recovery_command".into(), command.into()),
        ("recovery".into(), recovery.into()),
    ]
    .into();
    error
}

fn current(bytes: &[u8]) -> Result<Format> {
    let format: Format = decode(bytes)?;
    if !crate::workspaces::model::valid_id(&format.root_id)
        || (format.version >= 10) == format.identity.is_some()
    {
        return Err(Error::new(
            "corrupt_state",
            "invalid project state format header",
        ));
    }
    Ok(format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handover_older_formats_remain_read_only_until_writer_converts_to_current() {
        for source_version in [10, 11, 12, 13, 14, 15, 16, 17, 18] {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path().join("state");
            let store = super::super::Store::open(&root).unwrap();
            drop(store);
            let marker = root.join("format.json");
            let snapshot = root.join("registry.json");
            let journal = root.join("journal.jsonl");
            let mut format: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
            format["version"] = source_version.into();
            let mut entry: super::super::Entry =
                decode(&std::fs::read(&snapshot).unwrap()).unwrap();
            entry.version = source_version;
            entry.state.version = source_version;
            entry.state.gateway_port = Some(4780);
            entry.digest = super::super::digest_version(
                source_version,
                &entry.root_id,
                &entry.previous,
                &entry.state,
            )
            .unwrap();
            super::super::atomic(&marker, &serde_json::to_vec(&format).unwrap()).unwrap();
            super::super::atomic(&snapshot, &super::super::encode(&entry).unwrap()).unwrap();
            let mut bytes = super::super::journal::checkpoint(&entry).unwrap();
            bytes.push(b'\n');
            super::super::atomic(&journal, &bytes).unwrap();
            let before = std::fs::read(&marker).unwrap();
            #[cfg(unix)]
            if source_version >= 17 {
                assert_eq!(
                    super::super::handover_source(&root).unwrap(),
                    source_version
                );
            }
            assert_eq!(
                super::super::Store::snapshot(&root).unwrap().version,
                source_version
            );
            assert_eq!(std::fs::read(&marker).unwrap(), before);
            let writer = super::super::Store::open(&root).unwrap();
            assert_eq!(writer.state.version, VERSION);
            assert_eq!(writer.state.gateway_port, Some(4780));
            drop(writer);
            assert_eq!(
                super::super::Store::snapshot(&root).unwrap().version,
                VERSION
            );
        }
    }

    #[test]
    fn current_snapshot_reads_do_not_rewrite_record_files() {
        let root = tempfile::tempdir().unwrap();
        let state_root = root.path().join("state");
        let store = super::super::Store::open(&state_root).unwrap();
        let sequence = store.state.sequence;
        drop(store);
        let files = ["format.json", "registry.json", "journal.jsonl"];
        let before = files.map(|name| std::fs::read(state_root.join(name)).unwrap());
        let state = super::super::Store::snapshot(&state_root).unwrap();
        assert_eq!(state.version, VERSION);
        assert_eq!(state.sequence, sequence);
        for (name, bytes) in files.into_iter().zip(before) {
            assert_eq!(std::fs::read(state_root.join(name)).unwrap(), bytes);
        }
    }

    #[test]
    fn upgrade_dispatch_checks_version_before_decoding_an_unknown_body() {
        let root = Path::new("/acme/.hub/local/state");
        for version in [6, 7, u64::from(VERSION) + 1] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "version": version, "unknown_body": {"preserved": true}
            }))
            .unwrap();
            let error = format(root, &bytes).err().unwrap();
            assert_eq!(error.code, "state_version");
            assert_eq!(error.context["observed_version"], version);
            assert_eq!(error.context["supported_version"], VERSION);
            assert_eq!(error.context["path"], serde_json::json!(root));
            assert_eq!(
                error.context["recovery_command"],
                "hub --project /acme doctor"
            );
            assert_eq!(
                error.context["reason"],
                if version < u64::from(VERSION) {
                    "migration_unavailable"
                } else {
                    "newer_format"
                }
            );
            let recovery = error.context["recovery"].as_str().unwrap();
            assert!(recovery.contains("hub --project /acme doctor"));
            assert!(error.message.contains(&version.to_string()));
            assert!(error.message.contains(&VERSION.to_string()));
            assert!(error.message.contains("/acme/.hub/local/state"));
        }
        let identity = serde_json::json!({"device":1,"inode":2});
        let header = |version: u32, identity: Option<&serde_json::Value>| {
            let mut value = serde_json::json!({"version":version,"root_id":"0".repeat(32)});
            if let Some(identity) = identity {
                value["identity"] = identity.clone();
            }
            serde_json::to_vec(&value).unwrap()
        };
        assert!(format(root, &header(9, Some(&identity))).is_ok());
        assert!(format(root, &header(VERSION, None)).is_ok());
        for bytes in [header(9, None), header(VERSION, Some(&identity))] {
            assert_eq!(format(root, &bytes).err().unwrap().code, "corrupt_state");
        }
        for bytes in [b"{}".as_slice(), b"{\"version\":-1}", b"broken"] {
            assert_eq!(format(root, bytes).err().unwrap().code, "corrupt_state");
        }
    }

    #[test]
    fn version_refusals_preserve_records_through_preflight_snapshot_and_open() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("state");
        drop(super::super::Store::open(&root).unwrap());
        let files = ["format.json", "registry.json", "journal.jsonl"];
        for version in [4, 5, 6, 7, VERSION + 1] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "version":version, "unknown_body":true
            }))
            .unwrap();
            std::fs::write(root.join("format.json"), bytes).unwrap();
            let before = files.map(|name| std::fs::read(root.join(name)).unwrap());
            let errors = [
                super::super::check_format(&root).unwrap_err(),
                super::super::Store::snapshot(&root).unwrap_err(),
                super::super::Store::open(&root).err().unwrap(),
            ];
            for error in errors {
                assert_eq!(error.code, "state_version");
                assert_eq!(error.context["observed_version"], version);
                assert_eq!(error.context["supported_version"], VERSION);
                assert_eq!(error.context["path"], serde_json::json!(root));
            }
            for (name, bytes) in files.into_iter().zip(before) {
                assert_eq!(std::fs::read(root.join(name)).unwrap(), bytes);
            }
        }
    }
}
