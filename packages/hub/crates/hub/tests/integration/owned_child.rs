//! A test-owned launcher is killed and reaped even when an assertion unwinds.

pub(crate) struct OwnedChild(pub(crate) std::process::Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
fn an_assertion_failure_kills_and_reaps_the_owned_launcher() {
    let child = std::process::Command::new("/bin/sleep")
        .arg("300")
        .spawn()
        .unwrap();
    let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap());
    let unwound = std::panic::catch_unwind(move || {
        let _launcher = OwnedChild(child);
        panic!("fixture assertion failure");
    });
    assert!(unwound.is_err());
    assert_eq!(
        nix::sys::wait::waitpid(pid, None),
        Err(nix::errno::Errno::ECHILD)
    );
}
