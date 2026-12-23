//! Live processes working inside a folder.

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

/// A live process whose working directory is inside the folder asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    pub pid: u32,
    pub name: String,
    pub directory: PathBuf,
}

/// Processes working in `folder`, a canonical path, or below it, by PID.
/// Processes this account cannot inspect, and those not reached before
/// `until`, are left out, so an empty list does not prove the folder unused.
#[must_use]
pub fn users(folder: &Path, until: Instant) -> Vec<User> {
    let mut users: Vec<_> = host::pids()
        .into_iter()
        .take_while(|_| Instant::now() < until)
        .filter_map(|pid| {
            let directory = host::directory(pid)?;
            directory.starts_with(folder).then(|| User {
                pid,
                name: host::name(pid),
                directory,
            })
        })
        .collect();
    users.sort_by_key(|user| user.pid);
    users
}

#[cfg(target_os = "macos")]
mod host {
    use libproc::{
        proc_pid::{self, PIDInfo, PidInfoFlavor, pidinfo},
        processes::{ProcFilter, pids_by_type},
    };
    use std::{ffi::OsString, os::unix::ffi::OsStringExt, path::PathBuf};

    #[repr(transparent)]
    struct Directories(nix::libc::proc_vnodepathinfo);

    impl PIDInfo for Directories {
        fn flavor() -> PidInfoFlavor {
            PidInfoFlavor::VNodePathInfo
        }
    }

    pub(super) fn pids() -> Vec<u32> {
        pids_by_type(ProcFilter::All).unwrap_or_default()
    }

    pub(super) fn directory(pid: u32) -> Option<PathBuf> {
        let Directories(found) = pidinfo(i32::try_from(pid).ok()?, 0).ok()?;
        let path: Vec<u8> = found
            .pvi_cdir
            .vip_path
            .iter()
            .flatten()
            .map(|byte| byte.cast_unsigned())
            .take_while(|byte| *byte != 0)
            .collect();
        (!path.is_empty()).then(|| OsString::from_vec(path).into())
    }

    pub(super) fn name(pid: u32) -> String {
        i32::try_from(pid)
            .ok()
            .and_then(|pid| proc_pid::name(pid).ok())
            .unwrap_or_default()
    }
}

#[cfg(target_os = "linux")]
mod host {
    use std::{fs, path::PathBuf};

    pub(super) fn pids() -> Vec<u32> {
        fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
            .collect()
    }

    pub(super) fn directory(pid: u32) -> Option<PathBuf> {
        fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    pub(super) fn name(pid: u32) -> String {
        fs::read_to_string(format!("/proc/{pid}/comm"))
            .unwrap_or_default()
            .trim_end()
            .to_owned()
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod host {
    use std::path::PathBuf;

    pub(super) fn pids() -> Vec<u32> {
        Vec::new()
    }

    pub(super) fn directory(_pid: u32) -> Option<PathBuf> {
        None
    }

    pub(super) fn name(_pid: u32) -> String {
        String::new()
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;
    use std::{process::Command, time::Duration};

    #[test]
    fn finds_a_process_working_below_the_folder_and_not_beside_it() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let nested = base.join("acme/packages");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(base.join("acme-2")).unwrap();
        let mut child = Command::new("sleep")
            .arg("60")
            .current_dir(&nested)
            .spawn()
            .unwrap();
        let until = || Instant::now() + Duration::from_secs(10);
        let inside = users(&base.join("acme"), until());
        let beside = users(&base.join("acme-2"), until());
        let expired = users(&base.join("acme"), Instant::now());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(
            inside,
            [User {
                pid: child.id(),
                name: "sleep".into(),
                directory: nested
            }]
        );
        assert_eq!(beside, []);
        assert_eq!(expired, []);
    }
}
