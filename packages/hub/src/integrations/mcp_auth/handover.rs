//! Per-user auth succession: metadata is separate from credentials and transport bytes.
use super::{home::Home, private_state, transport};
use anyhow::{Result, ensure};
use canonic_process_kit::protocol::Identity;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

mod candidate;
mod checkpoint;
mod coordinator;
pub(super) use candidate::{Activation, serve};
pub(super) use checkpoint::point;
pub(super) use coordinator::Coordinator;

pub(super) const CAP: &str = "hub-auth-handover-v1";
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn same(a: &Identity, b: &Identity) -> bool {
    let product_caps = |identity: &Identity| {
        identity
            .capabilities
            .iter()
            .filter(|capability| {
                !matches!(
                    capability.as_str(),
                    canonic_process_kit::protocol::VERSION_RETIREMENT
                        | canonic_process_kit::protocol::CONNECTION_HANDOFF
                        | canonic_process_kit::protocol::FORCE_STOP
                )
            })
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
    };
    a.manager_id == b.manager_id
        && a.build == b.build
        && a.protocol == b.protocol
        && a.control_version == b.control_version
        && product_caps(a) == product_caps(b)
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    Preparing,
    Committed,
    Active,
    Deferred,
    Failed,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Transfer {
    pub(super) version: u32,
    pub(super) home: PathBuf,
    pub(super) binding: canonic_process_kit::endpoint::RootIdentity,
    pub(super) id: String,
    pub(super) source: String,
    pub(super) successor: Identity,
    pub(super) candidate: PathBuf,
    pub(super) digest: String,
    pub(super) authority_nonce: String,
    pub(super) transport: transport::Receipt,
    pub(super) fingerprint: String,
    pub(super) phase: Phase,
    pub(super) expires: u64,
}
pub(super) fn read(home: &Home) -> Result<Option<Transfer>> {
    let path = home.run().join("auth-handover.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let record: Transfer = private_state::read(home, &path)?;
    ensure!(
        record.version == 1
            && record.home == home.dir().canonicalize()?
            && record.binding == binding(home)?
            && record.candidate.is_absolute()
            && record.candidate.as_os_str().len() <= 4096
            && record.digest.len() == 64
            && valid_id(&record.id)
            && valid_id(&record.source)
            && valid_id(&record.successor.manager_id)
            && record.source != record.successor.manager_id,
        "Incompatible or foreign auth handover record"
    );
    Ok(Some(record))
}

fn binding(home: &Home) -> Result<canonic_process_kit::endpoint::RootIdentity> {
    Ok(canonic_process_kit::endpoint::Root::explicit(home.dir())?.identity()?)
}

fn random() -> Result<String> {
    super::sessions::grants_token()
        .map(|s| s.to_string())
        .map_err(|_| anyhow::anyhow!("No auth handover identity"))
}

fn candidate_root(home: &Home) -> Result<canonic_process_kit::endpoint::Root> {
    Ok(canonic_process_kit::endpoint::Root::explicit(
        home.run().join("c"),
    )?)
}

fn digest(path: &std::path::Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::{fmt::Write as _, io::Read};
    let meta = std::fs::metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= 512 * 1024 * 1024,
        "Invalid auth candidate image"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            (meta.uid() == nix::unistd::geteuid().as_raw() || meta.uid() == 0)
                && meta.mode() & 0o022 == 0,
            "Auth candidate image is not owned by this user"
        );
    }
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(hash
        .finalize()
        .iter()
        .fold(String::new(), |mut result, byte| {
            let _ = write!(result, "{byte:02x}");
            result
        }))
}

/// Cold startup cannot steal a committed activation from its exact successor.
pub(super) fn admit_start(home: &Home) -> Result<()> {
    recover_foreign_start(home)?;
    if let Some(mut record) = read(home)? {
        if record.phase == Phase::Committed {
            ensure!(
                super::record::now() > record.expires && !candidate_root(home)?.leased()?,
                "Auth handover activation is pending; retry shortly"
            );
            record.phase = Phase::Failed;
            write(home, &record)?;
        } else if record.phase == Phase::Preparing {
            ensure!(
                !candidate_root(home)?.leased()?,
                "An auth handover standby is settling; retry shortly"
            );
            record.phase = Phase::Failed;
            write(home, &record)?;
        }
    }
    Ok(())
}

/// Called only by cold manager startup after acquiring both the manager lease
/// and credential writer. Foreign copied metadata grants no adoption authority.
pub(super) fn recover_foreign_start(home: &Home) -> Result<()> {
    use canonic_process_kit::endpoint::{Lease, Root, RootIdentity};
    let mut foreign = Vec::new();
    for name in ["auth-handover.json", "auth-history.json"] {
        let path = home.run().join(name);
        if !path.try_exists()? {
            continue;
        }
        let value: serde_json::Value = private_state::read(home, &path)?;
        let saved_home: PathBuf = serde_json::from_value(value["home"].clone())?;
        let saved_binding: RootIdentity = serde_json::from_value(value["binding"].clone())?;
        ensure!(
            value["version"] == 1,
            "Unknown auth handover metadata version"
        );
        if saved_home != home.dir().canonicalize()? || saved_binding != binding(home)? {
            if name == "auth-handover.json"
                && matches!(value["phase"].as_str(), Some("preparing" | "committed"))
            {
                ensure!(
                    value["expires"]
                        .as_u64()
                        .is_some_and(|at| at < super::record::now()),
                    "Foreign auth activation may still be settling; retry after its expiry"
                );
            }
            foreign.push(path);
        }
    }
    if foreign.is_empty() {
        return Ok(());
    }
    let standby = candidate_root(home)?;
    standby.prepare()?;
    let _standby = Lease::acquire(&standby, Duration::ZERO)?;
    let transport = Root::explicit(home.run().join("t"))?;
    transport.prepare()?;
    let _transport = Lease::acquire(&transport, Duration::ZERO)?;
    for path in foreign {
        let archived = path.with_extension(format!("foreign-{}.json", random()?));
        std::fs::rename(&path, &archived)?;
        eprintln!(
            "hub mcp auth manager: preserved foreign handover metadata at {}",
            archived.display()
        );
    }
    Ok(())
}
pub(super) fn write(home: &Home, record: &Transfer) -> Result<()> {
    ensure!(
        record.home == home.dir().canonicalize()? && record.binding == binding(home)?,
        "Foreign auth handover writer"
    );
    private_state::write_observed(
        home,
        &home.run().join("auth-handover.json"),
        record,
        |stage| {
            if record.phase == Phase::Committed {
                point(
                    home,
                    &record.id,
                    stage,
                    Instant::now()
                        + Duration::from_secs(record.expires.saturating_sub(super::record::now())),
                )?;
            }
            Ok(())
        },
    )
}
pub(super) fn committed(
    home: &Home,
    attempt: &str,
    source: &str,
    destination: &transport::Destination,
    receipt: &transport::Receipt,
) -> Result<bool> {
    let record =
        read(home)?.ok_or_else(|| anyhow::anyhow!("Missing auth handover authority record"))?;
    Ok(record.id == attempt
        && record.successor.manager_id == destination.owner
        && record.authority_nonce == destination.nonce
        && record.source == source
        && same(&record.transport.identity, &receipt.identity)
        && record.transport.nonce == receipt.nonce
        && record.fingerprint == transport::fingerprint()
        && record.expires >= super::record::now()
        && matches!(record.phase, Phase::Committed | Phase::Active))
}
