//! Windows host checks for private descriptors, reparse refusal, file identity,
//! peer identity, bounded connect and owner-channel waits. Descriptors are read
//! back as SDDL, independently of the ACE walk that validation uses.

use super::*;
use crate::net::Listener;
use std::{io::Write, process::Command};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, SE_OBJECT_TYPE,
};

#[test]
fn stdio_child() {
    use std::io::Read;
    unsafe extern "C" {
        fn _write(fd: i32, bytes: *const c_void, count: u32) -> i32;
        fn _read(fd: i32, bytes: *mut c_void, count: u32) -> i32;
    }
    if std::env::var_os("ACME_STDIO_CHILD").is_none() {
        return;
    }
    let (mut input, mut output) = protect_stdio().unwrap();
    println!("stray Rust output");
    let text = b"stray CRT output\n";
    // SAFETY: both buffers remain valid for their exact supplied sizes; CRT
    // standard descriptors were redirected by the function under test.
    assert_eq!(
        unsafe { _write(1, text.as_ptr().cast(), u32::try_from(text.len()).unwrap()) },
        i32::try_from(text.len()).unwrap()
    );
    let mut byte = 0_u8;
    assert_eq!(unsafe { _read(0, (&raw mut byte).cast(), 1) }, 0);
    let mut frame = String::new();
    input.read_to_string(&mut frame).unwrap();
    write!(output, "private:{frame}").unwrap();
}

#[test]
fn stdio_protection_redirects_native_and_crt_streams() {
    use std::process::Stdio;
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "windows::tests::stdio_child", "--nocapture"])
        .env("ACME_STDIO_CHILD", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"frame").unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(stdout.contains("private:frame"), "{stdout}");
    assert!(!stdout.contains("stray"), "{stdout}");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("stray Rust output"), "{stderr}");
    assert!(stderr.contains("stray CRT output"), "{stderr}");
}

fn sddl(path: &Path) -> String {
    object_sddl(&open(path, false).unwrap().into(), SE_FILE_OBJECT)
}

/// The descriptor of an object opened with `READ_CONTROL`.
pub(super) fn object_sddl(object: &OwnedHandle, kind: SE_OBJECT_TYPE) -> String {
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    let information =
        OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION;
    // SAFETY: the handle has READ_CONTROL; the descriptor is owned by the guard.
    let status = unsafe {
        GetSecurityInfo(
            object.as_raw_handle(),
            kind,
            information,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut descriptor,
        )
    };
    assert_eq!(status, 0);
    let _descriptor = Local(descriptor);
    descriptor_text(descriptor, information)
}

fn descriptor_text(descriptor: PSECURITY_DESCRIPTOR, information: u32) -> String {
    let mut text = ptr::null_mut();
    // SAFETY: the descriptor is valid; the string is owned by the guard below.
    check(unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            information,
            &raw mut text,
            ptr::null_mut(),
        )
    })
    .unwrap();
    let _text = Local(text.cast());
    // SAFETY: the conversion returned a NUL-terminated string kept alive above.
    unsafe { wide_string(text) }.unwrap()
}

/// The DACL section's entries, such as `(A;OICI;FA;;;S-1-5-...)`.
pub(super) fn dacl_entries(sddl: &str) -> Vec<String> {
    let dacl = sddl.split("D:").nth(1).unwrap();
    let dacl = dacl.split("S:").next().unwrap();
    dacl.split('(')
        .skip(1)
        .map(|entry| format!("({}", entry.trim_end_matches(|c| c != ')')))
        .collect()
}

fn user_sid() -> String {
    sid_string(user().unwrap()).unwrap()
}

/// The current user as SDDL text writes it: an alias such as `LA` for a
/// well-known account like the built-in Administrator, otherwise `S-1-5-...`.
pub(super) fn sddl_user() -> String {
    let descriptor = Descriptor::from_sddl(&format!("O:{}", user_sid())).unwrap();
    let text = descriptor_text(descriptor.0.0, OWNER_SECURITY_INFORMATION);
    text.strip_prefix("O:").unwrap().to_owned()
}

#[test]
fn installation_open_validates_the_read_handle() {
    use std::io::Read as _;
    use windows_sys::Win32::Storage::FileSystem::CREATE_NEW;

    fn create(path: &Path, trustees: &str) -> File {
        let user = user_sid();
        let descriptor = Descriptor::from_sddl(&format!(
            "O:{user}D:P(A;;FA;;;{user}){trustees}S:(ML;;NW;;;ME)"
        ))
        .unwrap();
        let attributes = descriptor.attributes();
        let path = wide(path);
        // SAFETY: the terminated pathname and descriptor remain live, and
        // CREATE_NEW returns a new uniquely owned handle on success.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ,
                &raw const attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        assert_ne!(handle, INVALID_HANDLE_VALUE);
        // SAFETY: the check above established a valid owned file handle.
        File::from(unsafe { OwnedHandle::from_raw_handle(handle) })
    }

    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("acme");
    create_private_directory(&directory).unwrap();
    let path = directory.join("command");
    let mut created = create(&path, "(A;;FA;;;SY)(A;;FA;;;BA)");
    created.write_all(b"installed command").unwrap();
    drop(created);

    let mut opened = open_user_installation_file(&path).unwrap();
    let mut contents = String::new();
    opened.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "installed command");
    drop(opened);
    assert!(open_user_installation_file(&directory).is_err());
    let alias = directory.join("alias");
    std::fs::hard_link(&path, alias).unwrap();
    assert!(open_user_installation_file(&path).is_err());
    let foreign = directory.join("foreign");
    drop(create(&foreign, "(A;;FR;;;WD)"));
    assert!(open_user_installation_file(&foreign).is_err());
}

#[test]
fn created_directories_and_anchors_have_one_protected_user_entry_and_the_user_owner() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("acme");
    create_private_directory(&directory).unwrap();
    let sid = sddl_user();
    let text = sddl(&directory);
    assert!(text.starts_with(&format!("O:{sid}")), "{text}");
    assert!(text.contains("D:P"), "{text}");
    assert_eq!(
        dacl_entries(&text),
        [format!("(A;OICI;FA;;;{sid})")],
        "{text}"
    );
    assert!(!text.contains(";HI)") && !text.contains(";SI)"), "{text}");
    assert!(private(&directory, Kind::Directory).unwrap().is_some());

    let anchor = open_anchor(&directory.join("manager.lock")).unwrap();
    assert!(private_file(&anchor, true).unwrap());
    let text = sddl(&directory.join("manager.lock"));
    assert!(text.starts_with(&format!("O:{sid}")), "{text}");
    assert_eq!(dacl_entries(&text), [format!("(A;;FA;;;{sid})")], "{text}");
}

#[test]
fn inherited_permissive_and_reparse_roots_are_refused_without_changes() {
    let temporary = tempfile::tempdir().unwrap();
    let ordinary = temporary.path().join("ordinary");
    std::fs::create_dir(&ordinary).unwrap();
    let before = sddl(&ordinary);
    assert!(private(&ordinary, Kind::Directory).unwrap().is_none());
    assert_eq!(sddl(&ordinary), before);

    let target = temporary.path().join("target");
    create_private_directory(&target).unwrap();
    let junction = temporary.path().join("junction");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(private(&target, Kind::Directory).unwrap().is_some());
    assert!(private(&junction, Kind::Directory).unwrap().is_none());

    let file = temporary.path().join("manager.sock");
    std::fs::write(&file, b"acme").unwrap();
    assert!(private(&file, Kind::Socket).unwrap().is_none());
    assert!(socket_identity(&file).unwrap().is_none());
    assert_eq!(std::fs::read(&file).unwrap(), b"acme");
}

#[test]
fn private_browser_lock_excludes_independent_handles_and_releases_on_drop() {
    use crate::{Error, endpoint::lock_private_file};

    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("private").join("browser.lock");
    let first = lock_private_file(&path).unwrap();
    assert!(matches!(
        lock_private_file(&path),
        Err(Error::AlreadyRunning)
    ));
    drop(first);
    lock_private_file(&path).unwrap();
}

#[test]
fn private_child_file_refuses_an_extra_link() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("private");
    create_private_directory(&directory).unwrap();
    let path = directory.join("fixture");
    let file = open_anchor(&path).unwrap();
    assert!(crate::endpoint::check_private_child_file(&file).is_ok());
    std::fs::hard_link(&path, directory.join("alias")).unwrap();
    assert!(crate::endpoint::check_private_child_file(&file).is_err());
}

#[test]
#[ignore = "raising an object's label above medium needs an elevated session"]
fn an_existing_object_labelled_above_medium_is_refused_without_changes() {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path().join("acme");
    create_private_directory(&directory).unwrap();
    let status = Command::new("icacls")
        .arg(&directory)
        .args(["/setintegritylevel", "H"])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let before = sddl(&directory);
    assert!(before.contains(";HI)"), "{before}");
    assert!(private(&directory, Kind::Directory).unwrap().is_none());
    assert_eq!(sddl(&directory), before);
}

#[test]
fn restricted_sockets_are_private_and_identity_changes_on_replacement() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("acme");
    create_private_directory(&root).unwrap();
    let path = root.join("manager.sock");
    let listener = Listener::bind(&path).unwrap();
    restrict_socket(&path).unwrap();
    let sid = sddl_user();
    let text = sddl(&path);
    assert!(text.starts_with(&format!("O:{sid}")), "{text}");
    assert!(text.contains("D:P"), "{text}");
    assert_eq!(dacl_entries(&text), [format!("(A;;FA;;;{sid})")], "{text}");
    let first = private(&path, Kind::Socket).unwrap().unwrap();
    assert_eq!(socket_identity(&path).unwrap(), Some(first));
    assert_eq!(path_identity(&path).unwrap(), first);

    drop(listener);
    std::fs::remove_file(&path).unwrap();
    let _replacement = Listener::bind(&path).unwrap();
    restrict_socket(&path).unwrap();
    assert_ne!(private(&path, Kind::Socket).unwrap().unwrap(), first);
}

#[test]
fn same_user_peers_pass_in_both_directions_and_connect_is_bounded() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("acme");
    create_private_directory(&root).unwrap();
    let path = root.join("manager.sock");
    let listener = Listener::bind(&path).unwrap();
    restrict_socket(&path).unwrap();
    let client = connect(&path, Duration::from_secs(2)).unwrap();
    let (server, _) = listener.accept().unwrap();
    assert!(peer_is_user(&client).unwrap());
    assert!(peer_is_user(&server).unwrap());

    let absent = root.join("absent.sock");
    let started = Instant::now();
    let error = connect(&absent, Duration::from_millis(200)).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(2), "{error}");
    assert!(
        matches!(connect(&path, Duration::ZERO), Err(e) if e.kind() == io::ErrorKind::InvalidInput)
    );
}

#[test]
fn a_forged_sid_for_another_account_fails_the_peer_comparison() {
    let user = user().unwrap();
    assert!(is_user(user));
    // The same domain with the final relative ID changed names another account.
    let mut forged = user.0.clone();
    let last = forged.len() - 4;
    let rid = u32::from_le_bytes(forged[last..].try_into().unwrap());
    forged[last..].copy_from_slice(&rid.wrapping_add(1).to_le_bytes());
    assert!(!is_user(&Sid(forged)));
}

/// Start deleting `path` and keep the deletion pending while the handle lives.
fn hold_deletion(path: &Path) -> File {
    use windows_sys::Win32::Storage::FileSystem::{FILE_DISPOSITION_INFO, FileDispositionInfo};

    let pending = OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .unwrap();
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: the handle has DELETE access; the pointer and size describe
    // `disposition`, which outlives the call. Keeping the handle holds deletion pending.
    check(unsafe {
        SetFileInformationByHandle(
            pending.as_raw_handle(),
            FileDispositionInfo,
            (&raw const disposition).cast(),
            u32::try_from(size_of::<FILE_DISPOSITION_INFO>()).unwrap(),
        )
    })
    .unwrap();
    // Establish a lasting access denial, rather than relying on a deletion race.
    assert_eq!(
        OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap_err()
            .raw_os_error(),
        i32::try_from(ERROR_ACCESS_DENIED).ok()
    );
    pending
}

/// A launcher whose failure shows that a client reached it.
struct Refuse;
impl crate::launch::Launcher for Refuse {
    fn start(&self) -> crate::Result<()> {
        Err(crate::Error::Worker)
    }
}

#[test]
fn connect_or_start_reports_a_denial_that_outlasts_the_owner() {
    use crate::{Error, client, endpoint};

    let temporary = tempfile::tempdir().unwrap();
    let root = endpoint::Root::explicit(temporary.path().join("acme")).unwrap();
    let lease = endpoint::Lease::acquire(&root, Duration::ZERO).unwrap();
    let endpoint = lease.bind(true).unwrap();
    let _pending = hold_deletion(&root.socket(true));
    drop(endpoint);
    drop(lease);
    let result = client::connect(&root, Some(&Refuse), &client::Options::default());
    assert!(
        matches!(&result, Err(Error::Io(e)) if e.raw_os_error() == i32::try_from(ERROR_ACCESS_DENIED).ok()),
        "{result:?}"
    );
}

#[test]
fn connect_or_start_outlasts_a_slow_socket_deletion() {
    use crate::{Error, client, endpoint};

    let temporary = tempfile::tempdir().unwrap();
    let root = endpoint::Root::explicit(temporary.path().join("acme")).unwrap();
    let lease = endpoint::Lease::acquire(&root, Duration::ZERO).unwrap();
    let endpoint = lease.bind(true).unwrap();
    let pending = hold_deletion(&root.socket(true));
    let caller_root = root.clone();
    let caller = std::thread::spawn(move || {
        client::connect(&caller_root, Some(&Refuse), &client::Options::default())
    });
    // Longer than one path retry, as when the deleting process is descheduled.
    std::thread::sleep(DELETION_SETTLE * 4);
    let waited = !caller.is_finished();
    drop(pending);
    drop(endpoint);
    drop(lease);
    // Reaching the launcher shows the client waited for the old owner.
    let result = caller.join().unwrap();
    assert!(matches!(result, Err(Error::Worker)), "{result:?}");
    assert!(waited);
}

#[test]
fn pending_socket_deletion_respects_connection_and_readiness_budgets() {
    use crate::{client, endpoint};

    let temporary = tempfile::tempdir().unwrap();
    let root = endpoint::Root::explicit(temporary.path().join("acme")).unwrap();
    let lease = endpoint::Lease::acquire(&root, Duration::ZERO).unwrap();
    let _endpoint = lease.bind(true).unwrap();
    let _pending = hold_deletion(&root.socket(true));
    let budget = Duration::from_millis(5);
    let started = Instant::now();
    let result = endpoint::connect(&root, true, budget);
    assert!(
        matches!(result, Err(crate::Error::Io(e)) if e.raw_os_error() == i32::try_from(ERROR_ACCESS_DENIED).ok())
    );
    assert!(started.elapsed() < DELETION_SETTLE);
    let started = Instant::now();
    let result = client::connect(
        &root,
        None,
        &client::Options {
            readiness: budget,
            ..client::Options::default()
        },
    );
    assert!(matches!(result, Err(crate::Error::Starting)));
    assert!(started.elapsed() < DELETION_SETTLE);
}

#[test]
fn owner_waits_time_out_report_data_and_observe_eof_without_consuming() {
    let (stream, mut peer) = Stream::pair().unwrap();
    assert!(!wait_readable(&stream, Duration::ZERO).unwrap());
    assert!(!wait_readable(&stream, Duration::from_millis(20)).unwrap());
    peer.write_all(b"x").unwrap();
    assert!(wait_readable(&stream, Duration::from_secs(2)).unwrap());
    assert_eq!(peek(&stream).unwrap(), 1);
    assert_eq!(peek(&stream).unwrap(), 1);

    let (stream, peer) = Stream::pair().unwrap();
    drop(peer);
    assert!(wait_readable(&stream, Duration::from_secs(2)).unwrap());
    assert_eq!(peek(&stream).unwrap(), 0);
}

#[test]
fn account_profile_comes_from_the_token() {
    let profile = profile_directory().unwrap();
    assert!(profile.is_absolute(), "{}", profile.display());
    assert!(profile.is_dir(), "{}", profile.display());
}
