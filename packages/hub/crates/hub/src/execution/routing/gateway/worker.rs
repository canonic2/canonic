//! One retained gateway process; only its authenticated route controller changes.
use crate::execution::process::model::Native;
use crate::workspaces::model::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
};

#[cfg(unix)]
mod client;
#[cfg(unix)]
pub(crate) use client::Gateway;

/// IPv4 retains its numeric wire representation across manager handover.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Upstream {
    Ipv4(u16),
    Ipv6 { ipv6_port: u16 },
}

impl Upstream {
    pub(crate) fn new(port: u16, ipv6: bool) -> Self {
        if ipv6 {
            Self::Ipv6 { ipv6_port: port }
        } else {
            Self::Ipv4(port)
        }
    }

    pub(crate) fn address(self) -> SocketAddr {
        match self {
            Self::Ipv4(port) => (Ipv4Addr::LOCALHOST, port).into(),
            Self::Ipv6 { ipv6_port } => (Ipv6Addr::LOCALHOST, ipv6_port).into(),
        }
    }

    #[cfg(unix)]
    pub(crate) fn matches_proof(self, status: &str) -> bool {
        match self {
            Self::Ipv4(_) => status == "verified",
            Self::Ipv6 { .. } => status == "verified_ipv6",
        }
    }
}

impl From<u16> for Upstream {
    fn from(port: u16) -> Self {
        Self::Ipv4(port)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub(crate) host: String,
    pub(crate) workspace: String,
    pub(crate) generation: String,
    pub(crate) upstream: Option<Upstream>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub(crate) port: Option<u16>,
    pub(crate) routes: Vec<Route>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inventory {
    pub(crate) id: String,
    pub(crate) process: Native,
    pub(crate) snapshot: Snapshot,
}

#[cfg(unix)]
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Capabilities,
    CheckEndpoints {
        guards: std::collections::BTreeMap<String, Native>,
    },
    Listen {
        port: u16,
    },
    Close,
    Set {
        host: String,
        workspace: String,
        generation: String,
        upstream: Option<Upstream>,
    },
    Suspend {
        host: String,
        generation: String,
    },
    Withdraw {
        generation: String,
    },
    Status {
        configured: Option<u16>,
    },
    Live {
        host: String,
        generation: String,
    },
}

#[cfg(unix)]
pub(crate) fn serve(root: &Path) -> Result<()> {
    use crate::execution::process::{controller, native};
    use canonic_supervisor_kit::endpoint::{Lease, Root};
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    native::supported()?;
    let receipt = controller::gateway(root)?;
    let domain = Root::explicit(
        receipt
            .socket
            .parent()
            .expect("gateway endpoint parent")
            .join("g"),
    )
    .map_err(|_| Error::new("gateway_protocol", "invalid gateway lease root"))?;
    domain
        .prepare()
        .map_err(|_| Error::new("gateway_protocol", "gateway lease root unavailable"))?;
    let _lease = Lease::acquire(&domain, Duration::from_secs(3)).map_err(|_| {
        Error::new(
            "gateway_busy",
            "an existing gateway worker still owns this project",
        )
    })?;
    let birth = native::identity(std::process::id())?
        .ok_or_else(|| Error::new("gateway_identity", "gateway birth unavailable"))?;
    let mut controller = controller::server::Server::gateway(root, &birth)?;
    let proxy = super::proxy::Listener::bind(&receipt.socket)?;
    let relay = Arc::new(super::Relay::default());
    let closed = Arc::new(AtomicBool::new(false));
    let eof = Arc::clone(&closed);
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        eof.store(true, Ordering::SeqCst);
    });
    let signals = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&signals))?;
    }
    loop {
        if controller.poll_gateway(&relay)
            || signals.load(Ordering::SeqCst)
            || (closed.load(Ordering::SeqCst) && controller.legacy())
        {
            break;
        }
        proxy.poll(&relay);
        std::thread::sleep(Duration::from_millis(5));
    }
    relay.close()?;
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn serve(_root: &Path) -> Result<()> {
    Err(Error::new(
        "unsupported_platform",
        "gateway worker requires supported native process identities",
    ))
}
