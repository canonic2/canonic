//! Native persistent macOS volume UUID queries, without spawning a utility.
#![expect(
    unsafe_code,
    reason = "getattrlist has no safe binding; buffers and paths are bounded here"
)]

use super::{Error, Result};
use nix::libc;
use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path};

pub(super) fn uuid(path: &Path) -> Result<[u8; 16]> {
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| Error::new("path_identity", "path contains NUL"))?;
    let mut attributes = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    // getattrlist packs a u32 byte length followed by the 16 UUID bytes.
    let mut bytes = [0u8; 20];
    // SAFETY: a terminated path and initialized attribute list outlive the call;
    // the writable output is exactly the size passed to the kernel. NOFOLLOW
    // requests the volume of a symlink entry, not its possibly foreign target.
    let result = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut attributes).cast(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(Error::new(
            "identity_unavailable",
            format!(
                "persistent volume identity unavailable: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    let length = u32::from_ne_bytes(bytes[..4].try_into().expect("length field"));
    let uuid: [u8; 16] = bytes[4..].try_into().expect("UUID field");
    if length != 20 || uuid == [0; 16] {
        return Err(Error::new(
            "identity_unavailable",
            "filesystem returned no persistent volume UUID",
        ));
    }
    Ok(uuid)
}
