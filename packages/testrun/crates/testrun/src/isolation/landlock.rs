//! Linux Landlock write guard, applied by the hidden `testrun guard-exec`
//! helper before it executes the program, so any launcher (pipes or a PTY)
//! can use it.
//!
//! The ruleset handles every write right and, from ABI 4, TCP connect. Writes
//! are allowed beneath the given paths and `/dev`; connects only to the given
//! loopback ports, which include the allowlist proxy. Landlock does not tell
//! the caller what it blocked, so Linux results report no violations.

use std::ffi::CString;
use std::path::{Path, PathBuf};

const CREATE_RULESET_VERSION: u32 = 1;
const RULE_PATH_BENEATH: libc::c_int = 1;
const RULE_NET_PORT: libc::c_int = 2;
const NET_CONNECT_TCP: u64 = 1 << 1;

#[repr(C)]
struct RulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
}

#[repr(C, packed)]
struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
}

#[repr(C)]
struct NetPortAttr {
    allowed_access: u64,
    port: u64,
}

/// The kernel's Landlock ABI version, or 0 when unavailable.
pub(crate) fn abi() -> i64 {
    // SAFETY: the version query passes no attribute and only returns a number.
    let version = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<RulesetAttr>(),
            0usize,
            CREATE_RULESET_VERSION,
        )
    };
    version.max(0)
}

/// The installed Testrun executable that can run `guard-exec`.
pub(crate) fn helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    (exe.file_name()? == "testrun").then_some(exe)
}

fn write_access(abi: i64) -> u64 {
    // WRITE_FILE, REMOVE_DIR, REMOVE_FILE and the MAKE_* rights.
    let mut access = (1 << 1)
        | (1 << 4)
        | (1 << 5)
        | (1 << 6)
        | (1 << 7)
        | (1 << 8)
        | (1 << 9)
        | (1 << 10)
        | (1 << 11)
        | (1 << 12);
    if abi >= 2 {
        access |= 1 << 13; // REFER
    }
    if abi >= 3 {
        access |= 1 << 14; // TRUNCATE
    }
    access
}

/// Applies the guard to this process. Every later `exec` inherits it.
pub(crate) fn restrict(writable: &[PathBuf], ports: &[u16]) -> Result<(), String> {
    let abi = abi();
    if abi < 1 {
        return Err("Landlock is unavailable on this kernel".into());
    }
    let fs = write_access(abi);
    let attr = RulesetAttr {
        handled_access_fs: fs,
        handled_access_net: if abi >= 4 { NET_CONNECT_TCP } else { 0 },
    };
    // SAFETY: attr is a valid ruleset attribute of the given size.
    let ruleset = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &raw const attr,
            std::mem::size_of::<RulesetAttr>(),
            0u32,
        )
    };
    if ruleset < 0 {
        return Err(format!(
            "landlock_create_ruleset failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let ruleset = i32::try_from(ruleset).map_err(|_| "invalid ruleset descriptor".to_owned())?;
    for path in writable
        .iter()
        .map(PathBuf::as_path)
        .chain([Path::new("/dev")])
    {
        let Ok(name) = CString::new(path.as_os_str().as_encoded_bytes()) else {
            continue;
        };
        // SAFETY: opens a path for use as a rule anchor only.
        let fd = unsafe { libc::open(name.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if fd < 0 {
            continue;
        }
        let rule = PathBeneathAttr {
            allowed_access: fs,
            parent_fd: fd,
        };
        // SAFETY: the rule attribute is valid for the call.
        let added = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset,
                RULE_PATH_BENEATH,
                &raw const rule,
                0u32,
            )
        };
        // SAFETY: closes the anchor opened above.
        unsafe { libc::close(fd) };
        if added < 0 {
            return Err(format!(
                "landlock_add_rule failed for {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
    }
    if abi >= 4 {
        for port in ports {
            let rule = NetPortAttr {
                allowed_access: NET_CONNECT_TCP,
                port: u64::from(*port),
            };
            // SAFETY: the rule attribute is valid for the call.
            let added = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    ruleset,
                    RULE_NET_PORT,
                    &raw const rule,
                    0u32,
                )
            };
            if added < 0 {
                return Err(format!("landlock_add_rule failed for port {port}"));
            }
        }
    }
    // SAFETY: no_new_privs is required before restricting an unprivileged process.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err("prctl(PR_SET_NO_NEW_PRIVS) failed".into());
    }
    // SAFETY: restricts this process with the ruleset built above.
    let restricted = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0u32) };
    // SAFETY: the ruleset descriptor is no longer needed.
    unsafe { libc::close(ruleset) };
    if restricted < 0 {
        return Err(format!(
            "landlock_restrict_self failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// The `guard-exec` entry point: `--write PATH`..., `--port N`..., `--`, argv.
pub(crate) fn exec(args: &[String]) -> std::process::ExitCode {
    let mut writable = Vec::new();
    let mut ports = Vec::new();
    let mut rest = args;
    loop {
        match rest {
            [flag, value, tail @ ..] if flag == "--write" => {
                writable.push(PathBuf::from(value));
                rest = tail;
            }
            [flag, value, tail @ ..] if flag == "--port" => {
                if let Ok(port) = value.parse() {
                    ports.push(port);
                }
                rest = tail;
            }
            [separator, tail @ ..] if separator == "--" => {
                rest = tail;
                break;
            }
            _ => {
                eprintln!("testrun guard-exec: expected --write, --port or --");
                return std::process::ExitCode::from(2);
            }
        }
    }
    if rest.is_empty() {
        eprintln!("testrun guard-exec: missing program");
        return std::process::ExitCode::from(2);
    }
    if let Err(message) = restrict(&writable, &ports) {
        eprintln!("testrun guard-exec: {message}");
        return std::process::ExitCode::from(126);
    }
    let error = std::os::unix::process::CommandExt::exec(
        std::process::Command::new(&rest[0]).args(&rest[1..]),
    );
    eprintln!("testrun guard-exec: cannot execute {}: {error}", rest[0]);
    std::process::ExitCode::from(127)
}
