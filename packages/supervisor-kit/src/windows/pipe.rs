//! Overlapped named-pipe instances and the events that complete or cancel
//! their operations. A synchronous pipe handle runs one operation at a time,
//! so a pending read would hold back every write.

use super::{check, private_descriptor, process_is_user};
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_OBJECT_0,
    },
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
        WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
            PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
        },
        Threading::{
            CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
        },
    },
};

/// Bytes the system buffers in each direction of one instance.
const BUFFER: u32 = 64 * 1024;

/// A manual-reset event: once set, every present and later wait returns.
pub(crate) struct Event(OwnedHandle);

impl Event {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: null attributes and name create a fresh unnamed event.
        let handle = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: creation succeeded, so this is an open handle nobody else owns.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    pub(crate) fn set(&self) {
        // SAFETY: the event is open. Setting an open event cannot fail.
        unsafe { SetEvent(self.0.as_raw_handle()) };
    }

    /// Whether the event is set within `timeout`.
    pub(crate) fn wait(&self, timeout: Duration) -> bool {
        let millis = u32::try_from(timeout.as_millis()).unwrap_or(INFINITE - 1);
        // SAFETY: the event is open for the whole wait.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), millis) == WAIT_OBJECT_0 }
    }
}

/// One end of one connection, or an instance still waiting for its client.
pub(crate) struct Instance(OwnedHandle);

impl Instance {
    /// Create an instance of the NUL-terminated pipe `name` that only the
    /// current user of this computer can open. `first` refuses a name that
    /// already has an instance, whoever made it.
    pub(crate) fn new(name: &[u16], first: bool) -> io::Result<Self> {
        if name.last() != Some(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let descriptor = private_descriptor(false)?;
        let attributes = descriptor.attributes();
        let first = if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
        // SAFETY: `name` is NUL-terminated and `attributes` points to a
        // descriptor that outlives the call.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                &raw const attributes,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: creation succeeded, so this is an open handle nobody else owns.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(handle) }))
    }

    /// Wait for a client until `stop` is set. False means one connected and
    /// already left.
    pub(crate) fn connect(&self, stop: &Event) -> io::Result<bool> {
        let done = Event::new()?;
        // SAFETY: `overlapped` supplies a live pipe handle and an OVERLAPPED
        // that outlives the operation.
        let connected = self.overlapped(&done, &[stop], |pipe, overlapped| unsafe {
            ConnectNamedPipe(pipe, overlapped)
        });
        match connected {
            Err(error) if is(&error, ERROR_PIPE_CONNECTED) => Ok(true),
            Err(error) if is(&error, ERROR_NO_DATA) => Ok(false),
            other => other.map(|_| true),
        }
    }

    /// Compare the client process's token user with the effective user, as
    /// socket peers are compared.
    pub(crate) fn client_is_user(&self) -> io::Result<bool> {
        let mut pid = 0;
        // SAFETY: the pipe is open and `pid` is writable.
        check(unsafe { GetNamedPipeClientProcessId(self.0.as_raw_handle(), &raw mut pid) })?;
        Ok(process_is_user(pid))
    }

    /// Read what is available. The client's departure is an error; zero bytes
    /// mean only that it wrote none.
    pub(crate) fn read(
        &self,
        buffer: &mut [u8],
        done: &Event,
        stops: &[&Event],
    ) -> io::Result<usize> {
        let length = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        let start = buffer.as_mut_ptr();
        // SAFETY: the buffer is writable for `length` bytes and stays borrowed
        // until `overlapped` has seen the operation end.
        self.overlapped(done, stops, |pipe, overlapped| unsafe {
            ReadFile(pipe, start, length, ptr::null_mut(), overlapped)
        })
    }

    /// Write every byte, waiting while the client's buffer is full.
    pub(crate) fn write_all(
        &self,
        mut bytes: &[u8],
        done: &Event,
        stops: &[&Event],
    ) -> io::Result<()> {
        while !bytes.is_empty() {
            let length = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
            let start = bytes.as_ptr();
            // SAFETY: the bytes are readable for `length` and stay borrowed
            // until `overlapped` has seen the operation end.
            let written = self.overlapped(done, stops, |pipe, overlapped| unsafe {
                WriteFile(pipe, start, length, ptr::null_mut(), overlapped)
            })?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[written..];
        }
        Ok(())
    }

    /// Start one operation, then wait for it or for one of `stops`, distinct
    /// events, which cancels it; so does a failed wait. Returns only once the
    /// system no longer uses the operation's memory.
    fn overlapped(
        &self,
        done: &Event,
        stops: &[&Event],
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        let pipe = self.0.as_raw_handle();
        let done = done.0.as_raw_handle();
        let mut overlapped = OVERLAPPED {
            hEvent: done,
            ..Default::default()
        };
        if start(pipe, &raw mut overlapped) == 0 {
            let error = io::Error::last_os_error();
            if !is(&error, ERROR_IO_PENDING) {
                return Err(error);
            }
            // Windows refuses a wait that names one handle twice.
            let waits: Vec<HANDLE> = std::iter::once(done)
                .chain(stops.iter().map(|stop| stop.0.as_raw_handle()))
                .collect();
            let count = u32::try_from(waits.len()).unwrap_or(u32::MAX);
            // SAFETY: `waits` holds open, distinct events for the whole wait.
            if unsafe { WaitForMultipleObjects(count, waits.as_ptr(), 0, INFINITE) }
                != WAIT_OBJECT_0
            {
                // SAFETY: the pipe is open and `overlapped` names its pending
                // operation. One that ends first makes this a harmless error.
                unsafe { CancelIoEx(pipe, &raw const overlapped) };
            }
        }
        let mut transferred = 0;
        // SAFETY: the operation was started on this open pipe with this
        // OVERLAPPED. Waiting here keeps both it and the buffer alive until
        // the operation completes or its cancellation does.
        check(unsafe {
            GetOverlappedResult(pipe, &raw const overlapped, &raw mut transferred, 1)
        })?;
        Ok(transferred as usize)
    }
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == i32::try_from(code).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::tests::{dacl_entries, object_sddl, sddl_user};
    use windows_sys::Win32::Security::Authorization::SE_KERNEL_OBJECT;

    #[test]
    fn an_instance_admits_only_the_user_and_its_name_cannot_be_claimed_twice() {
        let name: Vec<u16> = format!(
            r"\\.\pipe\canonic-supervisor-kit-test-{}",
            std::process::id()
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        let first = Instance::new(&name, true).unwrap();
        let sddl = object_sddl(&first.0, SE_KERNEL_OBJECT);
        let user = sddl_user();
        assert!(sddl.starts_with(&format!("O:{user}")), "{sddl}");
        assert!(sddl.contains("D:P"), "{sddl}");
        assert_eq!(dacl_entries(&sddl), [format!("(A;;FA;;;{user})")], "{sddl}");
        assert!(Instance::new(&name, true).is_err());
        drop(Instance::new(&name, false).unwrap());
    }
}
