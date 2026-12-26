//! Wakes reads blocked on a connection being closed. On Windows, shutting a
//! socket down does not end a read another thread already started: it waits
//! until the peer closes too, which a stalled server never does.
#![expect(unsafe_code, reason = "std cannot cancel another thread's socket read")]

use std::{net::TcpStream, os::windows::io::AsRawSocket, ptr};
use windows_sys::Win32::{Foundation::HANDLE, System::IO::CancelIoEx};

/// Cancel every read and write pending on `stream` in any thread. Call it
/// after shutdown, so an operation that starts later fails by itself.
pub(super) fn cancel(stream: &TcpStream) {
    let socket = stream.as_raw_socket() as HANDLE;
    // SAFETY: `stream` keeps its socket open for the call. A null overlapped
    // pointer selects all pending operations and is never dereferenced.
    // Failure means nothing was pending.
    unsafe { CancelIoEx(socket, ptr::null()) };
}
