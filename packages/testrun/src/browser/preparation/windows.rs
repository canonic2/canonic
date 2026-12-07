//! Windows host capability, system-directory discovery and browser preparation locks.
use super::Host;
use crate::error::{Error, Result};
use std::{
    ffi::OsString,
    fs::{File, OpenOptions, TryLockError},
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE},
    System::{
        LibraryLoader::{GetModuleHandleA, GetProcAddress},
        SystemInformation::{
            GetSystemDirectoryW, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64,
        },
        Threading::{GetCurrentProcess, IsWow64Process2, MACHINE_ATTRIBUTES, UserEnabled},
    },
};

pub(super) fn detect_host() -> Option<Host> {
    let mut process_machine = 0;
    let mut native_machine = 0;
    // SAFETY: the current-process pseudo-handle and both writable outputs are valid.
    if unsafe {
        IsWow64Process2(
            GetCurrentProcess(),
            &raw mut process_machine,
            &raw mut native_machine,
        )
    } == 0
    {
        return None;
    }
    match native_machine {
        IMAGE_FILE_MACHINE_AMD64 if cfg!(target_arch = "x86_64") => Some(Host::WindowsX64),
        IMAGE_FILE_MACHINE_ARM64 if cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) => {
            Some(Host::WindowsArm64 {
                x64_emulation: x64_emulation_available(),
            })
        }
        _ => None,
    }
}

fn x64_emulation_available() -> bool {
    // Resolve the Windows 11 API at runtime to preserve Windows 10 support.
    // SAFETY: kernel32 is already loaded and the names are NUL terminated.
    let query = unsafe {
        let kernel = GetModuleHandleA(c"kernel32.dll".as_ptr().cast());
        if kernel.is_null() {
            return false;
        }
        GetProcAddress(kernel, c"GetMachineTypeAttributes".as_ptr().cast())
    };
    let Some(query) = query else {
        return false;
    };
    // SAFETY: this is the documented Win32 signature for the named export.
    let query =
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryMachine>(query) };
    let mut attributes = 0;
    // SAFETY: the output points to a writable MACHINE_ATTRIBUTES value.
    let result = unsafe { query(IMAGE_FILE_MACHINE_AMD64, &raw mut attributes) };
    result == 0 && attributes & UserEnabled != 0
}

type QueryMachine =
    unsafe extern "system" fn(u16, *mut MACHINE_ATTRIBUTES) -> windows_sys::core::HRESULT;

pub(in crate::browser) fn system_directory() -> Result<PathBuf> {
    let mut buffer = [0u16; 32768];
    // SAFETY: the buffer is writable for exactly the supplied number of units.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(Error::new(
            "HOST_IO",
            "Cannot locate the Windows system directory",
        ));
    }
    Ok(OsString::from_wide(&buffer[..length]).into())
}

pub(super) fn lock(root: &Path, id: &str) -> Result<File> {
    let unavailable = || Error::new("BUNDLE_IO", "Cannot lock the private browser cache");
    let mut options = OpenOptions::new();
    crate::artifacts::no_follow(&mut options);
    let file = options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(root.join(format!(".{id}.lock")))
        .map_err(|_| unavailable())?;
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file() || crate::artifacts::is_reparse_point(&metadata) {
        return Err(unavailable());
    }
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            let mut error = Error::new("TARGET_BUSY", "Browser preparation is already running");
            error.retryable = true;
            Err(error)
        }
        Err(TryLockError::Error(_)) => Err(unavailable()),
    }
}
