//! Account homes use temporary state. No provider login or local profile.
use canonic_agent_kit::codex::home::{Overlay, Share, resolve};
use std::{collections::BTreeMap, fs, path::PathBuf};

fn homes() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().expect("temporary root");
    let root = temp.path().canonicalize().expect("resolve root");
    (temp, root.join("shared"), root.join("account a"))
}

#[test]
fn lookup_and_configuration_keep_explicit_choices() {
    use std::{ffi::OsStr, process::Command};
    let (_temp, shared, account) = homes();
    let mut overrides = BTreeMap::new();
    assert_eq!(resolve(&overrides, &shared), shared.join(".codex"));
    overrides.insert("codex".to_owned(), account.clone());
    assert_eq!(resolve(&overrides, &shared), account);
    let overlay = Overlay::prepare(&shared, &account, &[]).unwrap();
    assert_eq!(overlay.shared(), shared);
    assert_eq!(overlay.account(), account);
    let mut cmd = Command::new("fixture");
    cmd.env_clear().arg("--host");
    overlay.configure(&mut cmd);
    let env = cmd.get_envs().collect::<BTreeMap<_, _>>();
    assert_eq!(env[OsStr::new("CODEX_HOME")], Some(account.as_os_str()));
    assert_eq!(
        env[OsStr::new("CODEX_SQLITE_HOME")],
        Some(shared.as_os_str())
    );
    assert_eq!(cmd.get_args().collect::<Vec<_>>(), [OsStr::new("--host")]);
    let [flag, setting] = overlay.marketplace_args().unwrap();
    assert_eq!(flag, "-c");
    let config = setting.parse::<toml_edit::DocumentMut>().unwrap();
    let bundled = account.join(".tmp/bundled-marketplaces/openai-bundled");
    assert_eq!(
        config["marketplaces"]["openai-bundled"]["source"].as_str(),
        bundled.to_str()
    );
}

#[test]
fn overlapping_roots_ambiguous_names_and_private_files_are_never_shared() {
    let (_temp, shared, account) = homes();
    for other in [&shared, &shared.join("nested")] {
        assert!(Overlay::prepare(&shared, other, &[]).is_err());
        assert!(Overlay::prepare(other, &shared, &[]).is_err());
    }
    for name in [
        "auth.json",
        "Auth.Lock",
        "models_cache.json",
        "models_cache.user.v2.json",
        "Models_Cache.Editor.JsOn",
        "memories",
        "tmp",
        "log",
        "logs/../auth.json",
        "..",
        r"..\state",
        "auth.json.",
        "state_5.sqlite",
        "state_5.SQLite-WAL",
        "state.sqlite-shm",
        "state.sqlite-journal",
    ] {
        assert!(
            Overlay::prepare(&shared, &account, &[Share::Directory(name)]).is_err(),
            "{name}"
        );
    }
    let duplicates = [Share::File("config.toml"), Share::Directory("CONFIG.TOML")];
    assert!(Overlay::prepare(&shared, &account, &duplicates).is_err());
    assert!(!account.exists());
    assert!(!shared.exists());
    fs::write(&shared, "not a directory").unwrap();
    assert!(Overlay::prepare(&shared, &account, &[]).is_err());
    assert!(!account.exists());
}

#[test]
fn conflicts_are_discovered_before_other_links_are_published() {
    let (_temp, shared, account) = homes();
    for root in [&account, &shared] {
        fs::create_dir(root).unwrap();
        fs::write(root.join("config.toml"), "local").unwrap();
    }
    let plan = [
        Share::Directory("archived_sessions"),
        Share::File("config.toml"),
    ];
    assert!(Overlay::prepare(&shared, &account, &plan).is_err());
    assert!(!account.join("archived_sessions").is_symlink());
    assert!(!shared.join("archived_sessions").exists());
    assert_eq!(
        fs::read_to_string(account.join("config.toml")).unwrap(),
        "local"
    );
    assert!(Overlay::prepare(&shared, &account, &[Share::File("absent")]).is_err());
}

#[cfg(unix)]
#[test]
fn approved_accounts_share_history_and_locks_without_copying_login_or_database_state() {
    use canonic_agent_kit::codex::home::THREADS;
    use std::os::unix::fs::PermissionsExt;
    let (temp, shared, account) = homes();
    let second = temp.path().canonicalize().unwrap().join("account b");
    fs::create_dir(&shared).unwrap();
    for file in [
        "auth.json",
        "models_cache.json",
        "config.toml",
        "state.sqlite",
        "state.sqlite-wal",
    ] {
        fs::write(shared.join(file), "base").unwrap();
    }
    let mut plan = THREADS.to_vec();
    plan.push(Share::File("config.toml"));
    for (root, user) in [(&account, "a"), (&second, "b")] {
        let layout = Overlay::prepare(&shared, root, &plan).unwrap();
        assert_eq!(layout.shared(), shared);
        assert_eq!(fs::metadata(root).unwrap().permissions().mode() & 0o077, 0);
        for file in [
            "auth.json",
            "models_cache.json",
            "state.sqlite",
            "state.sqlite-wal",
        ] {
            assert!(!root.join(file).exists());
        }
        fs::write(root.join("auth.json"), user).unwrap();
        fs::write(root.join("models_cache.editor.json"), user).unwrap();
        fs::create_dir(root.join("memories")).unwrap();
        Overlay::prepare(&shared, root, &plan).unwrap();
        assert_eq!(fs::read_to_string(root.join("auth.json")).unwrap(), user);
        assert_eq!(
            fs::read_to_string(root.join("config.toml")).unwrap(),
            "base"
        );
    }
    fs::write(account.join("sessions/thread"), "conversation").unwrap();
    fs::write(account.join(".sqlite-maintenance.lock"), "held").unwrap();
    assert_eq!(
        fs::read_to_string(second.join("sessions/thread")).unwrap(),
        "conversation"
    );
    assert_eq!(
        fs::read_to_string(second.join(".sqlite-maintenance.lock")).unwrap(),
        "held"
    );
    assert_eq!(
        fs::read_to_string(shared.join("auth.json")).unwrap(),
        "base"
    );
    assert!(Overlay::prepare(&shared, &account, THREADS).is_err());
}

#[cfg(unix)]
#[test]
fn linked_secrets_unexpected_targets_and_runtime_locks_are_preserved_and_refused() {
    use std::os::unix::fs::symlink;
    let (_temp, shared, account) = homes();
    fs::create_dir(&shared).unwrap();
    fs::create_dir(&account).unwrap();
    let secret = shared.join("auth.json");
    fs::write(&secret, "private").unwrap();
    for name in [
        "auth.json",
        "auth.lock",
        "models_cache.x.json",
        "state.sqlite-shm",
        "sessions",
    ] {
        let link = account.join(name);
        symlink(&secret, &link).unwrap();
        assert!(Overlay::prepare(&shared, &account, &[Share::Directory("sessions")]).is_err());
        assert_eq!(fs::read_link(&link).unwrap(), secret);
        fs::remove_file(link).unwrap();
    }
    fs::hard_link(&secret, account.join("auth.json")).unwrap();
    assert!(Overlay::prepare(&shared, &account, &[]).is_err());
    fs::remove_file(account.join("auth.json")).unwrap();
    symlink(&secret, shared.join("config.toml")).unwrap();
    assert!(Overlay::prepare(&shared, &account, &[Share::File("config.toml")]).is_err());
    fs::create_dir(account.join("thread-writer-locks")).unwrap();
    let lock = account.join("thread-writer-locks/active.lock");
    fs::write(&lock, "busy").unwrap();
    assert!(
        Overlay::prepare(
            &shared,
            &account,
            &[Share::Directory("thread-writer-locks")]
        )
        .is_err()
    );
    assert_eq!(fs::read_to_string(&lock).unwrap(), "busy");
}
