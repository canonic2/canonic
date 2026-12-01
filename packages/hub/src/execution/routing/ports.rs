//! Host-scoped durable IPv4/TCP leases; these records never authorize process signals.

#[cfg(unix)]
use crate::execution::process::model::PortLease;
#[cfg(unix)]
use crate::features::configuration::model::{Port, Recipe};
#[cfg(unix)]
use crate::workspaces::model::{Binding, Error, Result, id, valid_id};
#[cfg(unix)]
use crate::workspaces::storage;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(unix)]
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    net::TcpListener,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A loopback address supported by the observed listener. Wildcard listeners
/// are reachable on loopback in their own address family.
pub(crate) fn verified_loopback(status: &str) -> Option<IpAddr> {
    match status {
        "verified" | "verified_wildcard" => Some(Ipv4Addr::LOCALHOST.into()),
        "verified_ipv6" | "verified_wildcard_ipv6" => Some(Ipv6Addr::LOCALHOST.into()),
        _ => None,
    }
}

#[cfg(unix)]
pub(crate) struct Selection {
    pub(crate) leases: BTreeMap<String, PortLease>,
    probes: Vec<TcpListener>,
}

#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "host leases share the allocator's fallible interface"
)]
fn host_directory() -> Result<PathBuf> {
    Ok(PathBuf::from("/tmp").join(format!("canonic-hub-ports-{}", nix::unistd::geteuid())))
}

#[cfg(unix)]
fn locked(directory: &Path) -> Result<(Binding, File)> {
    storage::directory(directory)?;
    let directory = storage::binding(directory)?;
    if fs::metadata(&directory.path)?.uid() != nix::unistd::geteuid().as_raw() {
        return Err(Error::new(
            "port_lease_owner",
            "host lease directory has a different owner",
        ));
    }
    let path = directory.path.join("allocator.lock");
    if fs::symlink_metadata(&path).is_ok() {
        storage::regular(&path)?;
    }
    let lock = storage::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    storage::regular(&path)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok((directory, lock)),
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                return Err(Error::new(
                    "port_lease_busy",
                    "host port allocator is busy or unavailable",
                ));
            }
        }
    }
}

#[cfg(unix)]
fn path(lease: &PortLease) -> PathBuf {
    lease
        .directory
        .path
        .join(format!("tcp-127.0.0.1-{}.json", lease.port))
}

#[cfg(unix)]
impl Selection {
    pub(crate) fn allocate_node(
        recipe: &Recipe,
        target: &str,
        root_id: &str,
        workspace: &str,
        generation: &str,
        avoid: &BTreeSet<u16>,
    ) -> Result<Self> {
        crate::execution::process::native::supported()?;
        Self::at_services(
            host_directory,
            recipe
                .services
                .get_key_value(target)
                .into_iter()
                .map(|(name, service)| (name.as_str(), &*service.ports)),
            root_id,
            workspace,
            generation,
            avoid,
        )
    }

    pub(crate) fn allocate_publications(
        target: &str,
        declarations: &BTreeMap<String, Port>,
        root_id: &str,
        workspace: &str,
        generation: &str,
        avoid: &BTreeSet<u16>,
    ) -> Result<Self> {
        Self::at_services(
            host_directory,
            std::iter::once((target, declarations)),
            root_id,
            workspace,
            generation,
            avoid,
        )
    }

    #[cfg(test)]
    pub(crate) fn at(
        directory: &Path,
        recipe: &Recipe,
        root_id: &str,
        workspace: &str,
        generation: &str,
        avoid: &BTreeSet<u16>,
    ) -> Result<Self> {
        Self::at_services(
            || Ok(directory.to_owned()),
            recipe
                .services
                .iter()
                .map(|(name, service)| (name.as_str(), &*service.ports)),
            root_id,
            workspace,
            generation,
            avoid,
        )
    }

    fn at_services<'a>(
        directory: impl FnOnce() -> Result<PathBuf>,
        services: impl Iterator<Item = (&'a str, &'a BTreeMap<String, Port>)> + Clone,
        root_id: &str,
        workspace: &str,
        generation: &str,
        avoid: &BTreeSet<u16>,
    ) -> Result<Self> {
        let mut result = Self {
            leases: BTreeMap::new(),
            probes: Vec::new(),
        };
        if services
            .clone()
            .all(|(_, declarations)| declarations.is_empty())
        {
            return Ok(result);
        }
        let (directory, lock) = locked(&directory()?)?;
        let fixed: BTreeSet<_> = services
            .clone()
            .flat_map(|(_, declarations)| declarations.values().filter_map(|port| port.fixed))
            .collect();
        for (service, declarations) in services {
            for (name, declaration) in declarations {
                let mut selected = None;
                for _ in 0..128 {
                    let requested = declaration.fixed.unwrap_or(0);
                    let probe = match TcpListener::bind((Ipv4Addr::LOCALHOST, requested)) {
                        Ok(probe) => probe,
                        Err(error) => {
                            drop(lock);
                            return Err(unavailable(name, requested, &error));
                        }
                    };
                    let port = probe.local_addr()?.port();
                    let ipv6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
                        Ok(probe) => Some(probe),
                        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                            if declaration.fixed.is_none() {
                                continue;
                            }
                            drop(probe);
                            drop(lock);
                            return Err(unavailable(name, port, &error));
                        }
                        Err(_) => None,
                    };
                    let lease = PortLease {
                        name: name.clone(),
                        service: service.to_owned(),
                        address: "127.0.0.1".into(),
                        port,
                        fixed: declaration.fixed.is_some(),
                        token: id()?,
                        root_id: root_id.into(),
                        workspace_id: workspace.into(),
                        generation_id: generation.into(),
                        directory: directory.clone(),
                    };
                    if (declaration.fixed.is_some()
                        || (!avoid.contains(&port) && !fixed.contains(&port)))
                        && fs::symlink_metadata(path(&lease))
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    {
                        selected = Some((lease, probe, ipv6));
                        break;
                    }
                    if declaration.fixed.is_some() {
                        return Err(Error::new(
                            "port_leased",
                            format!("{name}: fixed port has a retained lease"),
                        ));
                    }
                }
                let (lease, probe, ipv6) = selected.ok_or_else(|| {
                    Error::new(
                        "port_capacity",
                        "no unleased dynamic port found in 128 probes",
                    )
                })?;
                result.leases.insert(name.clone(), lease);
                result.probes.push(probe);
                result.probes.extend(ipv6);
            }
        }
        Ok(result)
    }

    /// Called only after the same nonce-bearing intents have been journaled.
    pub(crate) fn claim(self) -> Result<()> {
        let Some(first) = self.leases.values().next() else {
            return Ok(());
        };
        let (_directory, _lock) = locked(&first.directory.path)?;
        for lease in self.leases.values() {
            storage::verify(&lease.directory)?;
            let file = path(lease);
            if fs::symlink_metadata(&file).is_ok() {
                return Err(Error::new(
                    "port_lease_mismatch",
                    "lease appeared before intent publication",
                ));
            }
            storage::atomic(&file, &storage::encode(lease)?)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn unavailable(name: &str, port: u16, error: &std::io::Error) -> Error {
    let holders = if port > 0 && error.kind() == std::io::ErrorKind::AddrInUse {
        crate::execution::process::probes::holders(port)
    } else {
        Vec::new()
    };
    let message = if holders.is_empty() {
        format!(
            "{name}: loopback port {port} cannot be bound ({})",
            error.kind()
        )
    } else {
        format!("{name}: loopback port {port} is held by PID(s) {holders:?}")
    };
    Error::new("port_unavailable", message)
}

/// Read-only evidence that none of these exact lease markers remains owned.
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn released(leases: &BTreeMap<String, PortLease>) -> Result<bool> {
    for lease in leases.values() {
        storage::verify(&lease.directory)?;
        let file = path(lease);
        match fs::symlink_metadata(&file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => {
                let saved: PortLease = storage::decode(&storage::read(&file)?)?;
                if saved == *lease {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

/// Missing markers are an idempotent release. Replacements are preserved.
#[cfg(unix)]
pub(crate) fn release(leases: &BTreeMap<String, PortLease>) -> Vec<String> {
    release_markers(leases, false)
}

/// A confirmed manual release can finish after another execution reuses a port.
#[cfg(unix)]
pub(crate) fn release_confirmed(leases: &BTreeMap<String, PortLease>) -> Vec<String> {
    release_markers(leases, true)
}

#[cfg(unix)]
fn release_markers(leases: &BTreeMap<String, PortLease>, confirmed: bool) -> Vec<String> {
    let mut errors = Vec::new();
    for lease in leases.values() {
        let outcome = (|| {
            storage::verify(&lease.directory)?;
            let (directory, _lock) = locked(&lease.directory.path)?;
            if directory != lease.directory {
                return Err(Error::new("port_lease_mismatch", "lease directory changed"));
            }
            let file = path(lease);
            if fs::symlink_metadata(&file).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                return Ok(());
            }
            let saved: PortLease = storage::decode(&storage::read(&file)?)?;
            if saved != *lease {
                if confirmed
                    && saved.directory == lease.directory
                    && saved.address == lease.address
                    && saved.port == lease.port
                    && saved.token != lease.token
                    && valid_id(&saved.token)
                {
                    return Ok(());
                }
                return Err(Error::new(
                    "port_lease_mismatch",
                    "lease marker belongs to another allocation",
                ));
            }
            fs::remove_file(file)?;
            storage::sync(&File::open(&directory.path)?)?;
            Ok(())
        })();
        if let Err(error) = outcome {
            errors.push(error.code);
        }
    }
    errors
}

#[cfg(all(test, unix))]
mod tests;
