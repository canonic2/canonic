//! The isolated libsystem sandbox calls Hub uses for its write guard.
#![expect(
    unsafe_code,
    reason = "Seatbelt has no safe Rust binding; these calls are the write guard"
)]

use std::ffi::{CStr, CString, c_char, c_int};

unsafe extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
    fn sandbox_check(pid: c_int, operation: *const c_char, kind: c_int, ...) -> c_int;
}

/// Applies profile source text to the calling process.
pub(super) fn apply(profile: &str) -> Result<(), String> {
    let profile = CString::new(profile).map_err(|_| "profile contains NUL".to_owned())?;
    let mut error: *mut c_char = std::ptr::null_mut();
    // SAFETY: `profile` is NUL-terminated and outlives the call. Flags 0 means
    // it is profile source; on failure `error` receives an allocated message.
    let status = unsafe { sandbox_init(profile.as_ptr(), 0, &raw mut error) };
    if status == 0 {
        return Ok(());
    }
    if error.is_null() {
        return Err(format!("status {status}"));
    }
    // SAFETY: a non-null `error` is a NUL-terminated string from sandbox_init.
    let message = unsafe { CStr::from_ptr(error) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: releases the message sandbox_init allocated, exactly once.
    unsafe { sandbox_free_error(error) };
    Err(message)
}

/// Whether the calling process is sandboxed: `sandbox_check` with no operation
/// and no filter (`SANDBOX_FILTER_NONE`) reports any applied profile.
pub(super) fn confined() -> bool {
    let pid = c_int::try_from(std::process::id()).unwrap_or(c_int::MAX);
    // SAFETY: a null operation with filter 0 takes no variadic arguments.
    unsafe { sandbox_check(pid, std::ptr::null(), 0) != 0 }
}
