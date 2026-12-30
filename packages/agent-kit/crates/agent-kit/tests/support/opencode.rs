use canonic_agent_kit::sessions::Limits;
use std::{path::Path, process::Command, time::Duration};

pub(super) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
}

pub(super) fn node(home: &Path) -> Command {
    let path = std::env::var_os("PATH").expect("test PATH");
    let exe = std::env::split_paths(&path)
        .map(|dir| dir.join("node"))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("test Node");
    let mut cmd = Command::new(exe);
    cmd.current_dir(home).env_clear().env("HOME", home);
    cmd
}

pub(super) fn limits() -> Limits {
    Limits {
        timeout: Some(Duration::from_secs(20)),
        ..Limits::default()
    }
}
