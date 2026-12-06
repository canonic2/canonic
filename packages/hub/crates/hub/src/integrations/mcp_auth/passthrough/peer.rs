//! Whether the other end of a loopback TCP connection belongs to this user.
//! Loopback TCP is open to every account on the host, so shared sessions and
//! endpoints that issue codes and tokens require this user's processes.
//! Any lookup failure refuses.
#![cfg_attr(
    target_os = "macos",
    expect(
        unsafe_code,
        reason = "libproc exposes socket ports through C unions; reads are bounded to TCP sockets"
    )
)]

#[cfg(target_os = "macos")]
use crate::execution::process::{model::Native, native};
#[cfg(any(not(target_os = "macos"), test))]
use std::net::SocketAddr;
use std::{cell::OnceCell, net::TcpStream};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
use crate::integrations::mcp_auth::passthrough::peer::windows::owned_by_this_user;

/// One accepted TCP connection's peer check, including failed lookups.
/// Never reuse this value for a different connection.
#[derive(Default)]
pub(super) struct Connection {
    #[cfg(not(target_os = "macos"))]
    same_user: OnceCell<bool>,
    #[cfg(target_os = "macos")]
    process: OnceCell<Option<Native>>,
}

impl Connection {
    pub(super) fn same_user(&self, stream: &TcpStream) -> bool {
        #[cfg(target_os = "macos")]
        return self.process(stream).is_some();
        #[cfg(not(target_os = "macos"))]
        *self.same_user.get_or_init(|| same_user(stream))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn process(&self, stream: &TcpStream) -> Option<&Native> {
        self.process.get_or_init(|| macos_process(stream)).as_ref()
    }
}

/// Whether the process on the other end of `stream` runs as this user.
#[cfg(not(target_os = "macos"))]
fn same_user(stream: &TcpStream) -> bool {
    let _span = crate::interface::trace::span("mcp.peer.lookup");
    crate::interface::trace::count("mcp_peer_lookups", 1);
    let (Ok(server), Ok(client)) = (stream.local_addr(), stream.peer_addr()) else {
        return false;
    };
    owned_by_this_user(server, client)
}

#[cfg(target_os = "linux")]
fn owned_by_this_user(server: SocketAddr, client: SocketAddr) -> bool {
    let uid = nix::unistd::getuid().as_raw();
    ["/proc/net/tcp", "/proc/net/tcp6"].iter().any(|table| {
        std::fs::read_to_string(table)
            .is_ok_and(|text| linux_owner(&text, server, client) == Some(uid))
    })
}

/// The owner of the client's socket in a `/proc/net/tcp` table: the row whose
/// local port is the client's and whose remote port is the server's.
#[cfg(any(target_os = "linux", test))]
fn linux_owner(table: &str, server: SocketAddr, client: SocketAddr) -> Option<u32> {
    let port = |field: &str| {
        field
            .rsplit_once(':')
            .and_then(|(_, port)| u16::from_str_radix(port, 16).ok())
    };
    table.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (local, remote, uid) = (fields.get(1)?, fields.get(2)?, fields.get(7)?);
        (port(local)? == client.port() && port(remote)? == server.port())
            .then(|| uid.parse().ok())
            .flatten()
    })
}

#[cfg(target_os = "macos")]
fn macos_process(stream: &TcpStream) -> Option<Native> {
    use libproc::{
        bsd_info::BSDInfo,
        file_info::{ListFDs, ProcFDType, pidfdinfo},
        net_info::{SocketFDInfo, SocketInfoKind},
        proc_pid::{listpidinfo, pidinfo},
        processes::{ProcFilter, pids_by_type},
    };
    let _span = crate::interface::trace::span("mcp.peer.lookup");
    crate::interface::trace::count("mcp_peer_lookups", 1);
    let (server, client) = (stream.local_addr().ok()?, stream.peer_addr().ok()?);
    // insi_lport and insi_fport hold the port in network byte order.
    let host_port = |raw: i32| u16::from_be(u16::try_from(raw & 0xffff).unwrap_or_default());
    let uid = nix::unistd::getuid().as_raw();
    let pids = pids_by_type(ProcFilter::All).ok()?;
    for pid in pids {
        let Ok(pid) = i32::try_from(pid) else {
            continue;
        };
        // Only this user's processes can hold an allowed connection; other
        // users' file descriptors cannot be read anyway.
        let Ok(info) = pidinfo::<BSDInfo>(pid, 0) else {
            continue;
        };
        if info.pbi_uid != uid {
            continue;
        }
        let Ok(fds) = listpidinfo::<ListFDs>(pid, info.pbi_nfiles as usize) else {
            continue;
        };
        for fd in fds {
            if !matches!(ProcFDType::from(fd.proc_fdtype), ProcFDType::Socket) {
                continue;
            }
            let Ok(socket) = pidfdinfo::<SocketFDInfo>(pid, fd.proc_fd) else {
                continue;
            };
            if !matches!(
                SocketInfoKind::from(socket.psi.soi_kind),
                SocketInfoKind::Tcp
            ) {
                continue;
            }
            // SAFETY: soi_kind says the union holds TCP socket information.
            let tcp = unsafe { socket.psi.soi_proto.pri_tcp };
            if host_port(tcp.tcpsi_ini.insi_lport) == client.port()
                && host_port(tcp.tcpsi_ini.insi_fport) == server.port()
                && let Some(process) = native::identity(u32::try_from(pid).ok()?).ok().flatten()
                && process.birth_seconds == info.pbi_start_tvsec
                && process.birth_micros == info.pbi_start_tvusec
            {
                return Some(process);
            }
        }
    }
    None
}

/// Platforms without a supported lookup refuse every connection.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn owned_by_this_user(_: SocketAddr, _: SocketAddr) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn a_connection_from_this_process_is_this_users() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        assert!(Connection::default().same_user(&server));
        drop(client);
    }

    #[test]
    fn the_proc_table_row_matches_both_ports() {
        let server: SocketAddr = "127.0.0.1:4850".parse().unwrap();
        let client: SocketAddr = "127.0.0.1:51000".parse().unwrap();
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:12F2 00000000:0000 0A 00000000:00000000 00:00000000 00000000   501        0 1 1\n\
   1: 0100007F:C738 0100007F:12F2 01 00000000:00000000 00:00000000 00000000   501        0 2 1\n\
   2: 0100007F:12F2 0100007F:C738 01 00000000:00000000 00:00000000 00000000   501        0 3 1\n";
        assert_eq!(linux_owner(table, server, client), Some(501));
        let other: SocketAddr = "127.0.0.1:51001".parse().unwrap();
        assert_eq!(linux_owner(table, server, other), None);
    }
}
