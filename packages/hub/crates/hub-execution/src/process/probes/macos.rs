//! Native listener inventory without filesystem or account-name lookups.
#![expect(
    unsafe_code,
    reason = "libproc exposes socket metadata through tagged C unions; each read checks its TCP kind and address family"
)]

use super::{Error, Result};
use libproc::{
    bsd_info::BSDInfo,
    file_info::{ListFDs, ProcFDType, pidfdinfo},
    net_info::{SocketFDInfo, SocketInfoKind, TcpSIState},
    proc_pid::{listpidinfo, pidinfo},
    processes::{ProcFilter, pids_by_type},
};
use std::{
    fmt::Write,
    net::{Ipv4Addr, Ipv6Addr},
    time::Instant,
};

/// Preserve the common listener field contract. Unreadable processes/descriptors
/// supply no evidence, as with the external inspector; native births are checked
/// by the caller before accepting any listed listener as owned.
pub(super) fn listeners(port: u16, until: Instant) -> Result<Option<Vec<u8>>> {
    let pids = pids_by_type(ProcFilter::All).map_err(|_| {
        Error::new(
            "runtime_probe_observation",
            "native process inventory unavailable",
        )
    })?;
    let mut fields = String::new();
    for pid in pids {
        if Instant::now() >= until {
            return Ok(None);
        }
        let Ok(pid) = i32::try_from(pid) else {
            continue;
        };
        let Ok(info) = pidinfo::<BSDInfo>(pid, 0) else {
            continue;
        };
        let Ok(fds) = listpidinfo::<ListFDs>(pid, info.pbi_nfiles as usize) else {
            continue;
        };
        for fd in fds {
            if Instant::now() >= until {
                return Ok(None);
            }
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
            // SAFETY: the kernel's socket-kind tag selects the TCP union member.
            let tcp = unsafe { socket.psi.soi_proto.pri_tcp };
            if !matches!(TcpSIState::from(tcp.tcpsi_state), TcpSIState::Listen)
                || u16::from_be(
                    u16::try_from(tcp.tcpsi_ini.insi_lport & 0xffff).expect("masked port"),
                ) != port
            {
                continue;
            }
            let (family, address) = match socket.psi.soi_family {
                nix::libc::AF_INET => {
                    // SAFETY: AF_INET selects the IPv4 member of the address union.
                    let raw = unsafe { tcp.tcpsi_ini.insi_laddr.ina_46.i46a_addr4.s_addr };
                    let address = Ipv4Addr::from(raw.to_ne_bytes());
                    (
                        "IPv4",
                        if address.is_unspecified() {
                            "*".into()
                        } else {
                            address.to_string()
                        },
                    )
                }
                nix::libc::AF_INET6 => {
                    // SAFETY: AF_INET6 selects the IPv6 member; its byte view is in network order.
                    let raw = unsafe { tcp.tcpsi_ini.insi_laddr.ina_6.s6_addr };
                    ("IPv6", format!("[{}]", Ipv6Addr::from(raw)))
                }
                _ => continue,
            };
            writeln!(
                fields,
                "p{pid}\nf{}\nt{family}\nn{address}:{port}",
                fd.proc_fd
            )
            .expect("string write");
            if fields.len() > 64 * 1024 {
                return Err(Error::new(
                    "runtime_probe_observation",
                    "listener inspection output exceeded its bound",
                ));
            }
        }
    }
    if Instant::now() >= until {
        return Ok(None);
    }
    Ok(Some(fields.into_bytes()))
}
