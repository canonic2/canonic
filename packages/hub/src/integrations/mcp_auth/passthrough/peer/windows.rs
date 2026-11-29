//! Match the client's IPv4 TCP endpoint to a process token's user SID.
//! The passthrough listens on IPv4 loopback; other address families refuse.
//! The TCP table identifies the creating PID, not a process creation time.
//! A socket retained after its creator exits can outlive PID reuse; rechecking
//! the PID while holding a process handle does not prove that socket's creator.
#![expect(
    unsafe_code,
    reason = "bounded Win32 TCP table and process token queries"
)]

use super::SocketAddr;
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    },
    Networking::WinSock::AF_INET,
    Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    },
};

pub(super) fn owned_by_this_user(server: SocketAddr, client: SocketAddr) -> bool {
    let Some(pid) = owner(server, client) else {
        return false;
    };
    // SAFETY: querying a PID grants no mutation rights. Failure refuses.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return false;
    }
    // SAFETY: successful OpenProcess returns a new owned handle.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let Some(peer) = user(process.as_raw_handle()) else {
        return false;
    };
    // SAFETY: GetCurrentProcess returns a pseudo-handle, never closed here.
    let Some(current) = user(unsafe { GetCurrentProcess() }) else {
        return false;
    };
    // SAFETY: successful TokenUser queries populated aligned, live buffers;
    // their SID pointers remain valid until these buffers are dropped.
    let equal = unsafe {
        EqualSid(
            (*peer.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            (*current.as_ptr().cast::<TOKEN_USER>()).User.Sid,
        ) != 0
    };
    // Keep the process handle alive and check the exact connection again so
    // an endpoint disappearing during the token query cannot authorize access.
    equal && owner(server, client) == Some(pid)
}

fn user(process: std::os::windows::io::RawHandle) -> Option<Vec<usize>> {
    let mut token = ptr::null_mut();
    // SAFETY: process is a live handle; token receives a new handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) } == 0 {
        return None;
    }
    // SAFETY: successful OpenProcessToken returned this owned handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut needed = 0;
    // SAFETY: null and zero request only the required buffer size.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &raw mut needed,
        )
    };
    if needed < u32::try_from(size_of::<TOKEN_USER>()).ok()? {
        return None;
    }
    let mut data = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    // SAFETY: buffer is aligned and writable for at least needed bytes.
    (unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            data.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    } != 0)
        .then_some(data)
}

fn owner(server: SocketAddr, client: SocketAddr) -> Option<u32> {
    let (SocketAddr::V4(server), SocketAddr::V4(client)) = (server, client) else {
        return None;
    };
    if !server.ip().is_loopback() || !client.ip().is_loopback() {
        return None;
    }
    let mut needed = 0;
    // SAFETY: the initial query requests only the required table size.
    let status = unsafe {
        GetExtendedTcpTable(
            ptr::null_mut(),
            &raw mut needed,
            0,
            u32::from(AF_INET),
            TCP_TABLE_OWNER_PID_CONNECTIONS,
            0,
        )
    };
    if status != ERROR_INSUFFICIENT_BUFFER {
        return None;
    }
    // The host table can grow between calls; retry with a finite bound.
    for _ in 0..3 {
        let mut data = vec![0u32; (needed as usize).div_ceil(size_of::<u32>())];
        // SAFETY: DWORD-aligned storage is at least needed bytes long.
        let status = unsafe {
            GetExtendedTcpTable(
                data.as_mut_ptr().cast(),
                &raw mut needed,
                0,
                u32::from(AF_INET),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != NO_ERROR {
            return None;
        }
        let count = *data.first()? as usize;
        let row_words = size_of::<MIB_TCPROW_OWNER_PID>() / size_of::<u32>();
        if count > data.len().saturating_sub(1) / row_words {
            return None;
        }
        for row in data[1..].chunks_exact(row_words).take(count) {
            // SAFETY: each complete row has DWORD alignment and the native row size.
            let row = unsafe { &*row.as_ptr().cast::<MIB_TCPROW_OWNER_PID>() };
            let port = |raw: u32| u16::from_be(u16::try_from(raw & 0xffff).unwrap_or_default());
            if row.dwLocalAddr.to_ne_bytes() == client.ip().octets()
                && row.dwRemoteAddr.to_ne_bytes() == server.ip().octets()
                && port(row.dwLocalPort) == client.port()
                && port(row.dwRemotePort) == server.port()
            {
                return Some(row.dwOwningPid);
            }
        }
        return None;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_connections_and_processes_refuse() {
        assert_eq!(
            owner(
                "127.0.0.1:0".parse().unwrap(),
                "127.0.0.1:0".parse().unwrap()
            ),
            None
        );
        assert!(user(ptr::null_mut()).is_none());
    }
}
