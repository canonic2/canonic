use super::*;
use serde_json::json;
use std::fs;

fn profile() -> (tempfile::TempDir, Profile) {
    let directory = tempfile::tempdir().expect("temporary profile");
    let profile = Profile::new(directory.path());
    (directory, profile)
}

fn write(profile: &Profile, document: &Value) {
    fs::write(profile.state_file(), document.to_string()).expect("write state");
}

fn saved(profile: &Profile) -> Value {
    serde_json::from_slice(&fs::read(profile.state_file()).expect("read state"))
        .expect("state stays JSON")
}

fn record(profile: &Profile, folder: &str) -> Result<bool> {
    let seen = profile.read()?.expect("state file");
    profile.record_trust(&seen, folder)
}

#[test]
fn a_folder_gets_its_own_trust_record_once_and_keeps_everything_else() {
    let (_directory, profile) = profile();
    // A trusted parent spares the dialog but not the project settings, so the
    // folder still gets its own record.
    write(
        &profile,
        &json!({
            "oauthAccount": {"emailAddress": "dev@example.com"},
            "projects": {
                "/srv": {"hasTrustDialogAccepted": true},
                "/srv/acme-feature": {"allowedTools": [], "hasTrustDialogAccepted": false},
            },
        }),
    );
    assert!(record(&profile, "/srv/acme-feature").unwrap());
    assert_eq!(
        saved(&profile),
        json!({
            "oauthAccount": {"emailAddress": "dev@example.com"},
            "projects": {
                "/srv": {"hasTrustDialogAccepted": true},
                "/srv/acme-feature": {"allowedTools": [], "hasTrustDialogAccepted": true},
            },
        })
    );
    assert!(!profile.state_lock().exists());
    // Already trusted: the file is left as it is.
    let before = fs::read(profile.state_file()).unwrap();
    assert!(!record(&profile, "/srv/acme-feature").unwrap());
    assert_eq!(fs::read(profile.state_file()).unwrap(), before);
    // A profile with no projects yet gains the one record.
    write(&profile, &json!({"numStartups": 3}));
    assert!(record(&profile, "/srv/acme-feature").unwrap());
    assert_eq!(
        saved(&profile),
        json!({"numStartups": 3, "projects": {"/srv/acme-feature": {"hasTrustDialogAccepted": true}}})
    );
}

#[test]
fn trust_edits_keep_unrelated_bytes_and_permissions() {
    let (_directory, profile) = profile();
    let source = "{\n  \"numStartups\": 3,\n  \"tipsHistory\": {\"b\": 1, \"a\": 2}\n}\n";
    fs::write(profile.state_file(), source).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(profile.state_file(), fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(record(&profile, "/srv/acme-feature").unwrap());
    let text = fs::read_to_string(profile.state_file()).unwrap();
    // Key order and formatting of untouched members survive the edit.
    assert!(
        text.contains("\"tipsHistory\": {\"b\": 1, \"a\": 2}"),
        "{text}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(profile.state_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn a_record_seen_under_the_lock_is_not_written_again() {
    let (_directory, profile) = profile();
    write(&profile, &json!({}));
    let stale = profile.read().unwrap().unwrap();
    // Claude Code saved the record after the caller read the file.
    write(
        &profile,
        &json!({"projects": {"/srv/acme-feature": {"hasTrustDialogAccepted": true}}}),
    );
    let before = fs::read(profile.state_file()).unwrap();
    assert!(!profile.record_trust(&stale, "/srv/acme-feature").unwrap());
    assert_eq!(fs::read(profile.state_file()).unwrap(), before);
}

#[test]
fn forgetting_a_folder_removes_only_its_own_record() {
    let (_directory, profile) = profile();
    write(
        &profile,
        &json!({
            "numStartups": 3,
            "projects": {
                "/srv/acme": {"hasTrustDialogAccepted": true},
                "/srv/acme-feature": {"allowedTools": [], "lastCost": 1.5},
                "/srv/acme-feature/sub": {"hasTrustDialogAccepted": true},
            },
        }),
    );
    assert!(profile.forget_folder("/srv/acme-feature").unwrap());
    assert_eq!(
        saved(&profile),
        json!({
            "numStartups": 3,
            "projects": {
                "/srv/acme": {"hasTrustDialogAccepted": true},
                "/srv/acme-feature/sub": {"hasTrustDialogAccepted": true},
            },
        })
    );
    assert!(!profile.state_lock().exists());
    // Nothing left to remove: the file is left as it is.
    let before = fs::read(profile.state_file()).unwrap();
    assert!(!profile.forget_folder("/srv/acme-feature").unwrap());
    assert_eq!(fs::read(profile.state_file()).unwrap(), before);
}

#[test]
fn forgetting_without_a_state_file_or_folder_does_nothing() {
    let (directory, profile) = profile();
    assert!(!profile.forget_folder("/srv/acme-feature").unwrap());
    assert!(!profile.state_file().exists());
    let absent = Profile::new(directory.path().join("missing"));
    assert!(!absent.forget_folder("/srv/acme-feature").unwrap());
    assert!(absent.read().unwrap().is_none());
}

#[test]
fn malformed_records_are_never_overwritten() {
    let (_directory, profile) = profile();
    for document in [
        json!({"projects": {"/srv/acme-feature": true}}),
        json!({"projects": ["/srv/acme-feature"]}),
    ] {
        write(&profile, &document);
        assert!(matches!(
            record(&profile, "/srv/acme-feature"),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            profile.forget_folder("/srv/acme-feature"),
            Err(Error::Invalid(_))
        ));
        assert_eq!(saved(&profile), document);
    }
    fs::write(profile.state_file(), "[1]").unwrap();
    assert!(matches!(profile.read(), Err(Error::Invalid(_))));
}

#[test]
fn a_record_that_would_outgrow_the_bound_is_refused() {
    let (_directory, profile) = profile();
    // Just inside the bound, the file has no room for the record.
    let history = "x".repeat(usize::try_from(STATE_LIMIT).unwrap() - 16);
    let document = json!({"history": history}).to_string();
    fs::write(profile.state_file(), &document).unwrap();
    assert!(matches!(
        record(&profile, "/srv/acme-feature"),
        Err(Error::Invalid(_))
    ));
    assert_eq!(fs::read_to_string(profile.state_file()).unwrap(), document);
}

#[test]
fn a_long_used_state_file_reads_past_the_setup_bound() {
    let (_directory, profile) = profile();
    let history = "x".repeat(usize::try_from(storage::LIMIT).unwrap() + 1024);
    write(&profile, &json!({"history": history, "projects": {}}));
    assert!(record(&profile, "/srv/acme-feature").unwrap());
    assert_eq!(
        saved(&profile)["history"].as_str().map(str::len),
        Some(history.len())
    );
}

#[cfg(unix)]
#[test]
fn a_linked_profile_folder_is_followed_and_a_linked_state_file_refused() {
    let (directory, profile) = profile();
    write(&profile, &json!({}));
    let linked = directory.path().with_extension("link");
    std::os::unix::fs::symlink(directory.path(), &linked).unwrap();
    let through_link = Profile::new(&linked);
    assert!(record(&through_link, "/srv/acme-feature").unwrap());
    assert_eq!(
        saved(&profile)["projects"]["/srv/acme-feature"]["hasTrustDialogAccepted"],
        true
    );
    fs::remove_file(&linked).unwrap();

    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("claude.json");
    fs::write(&target, "{}").unwrap();
    fs::remove_file(profile.state_file()).unwrap();
    std::os::unix::fs::symlink(&target, profile.state_file()).unwrap();
    assert!(profile.read().is_err());
    assert!(profile.forget_folder("/srv/acme-feature").is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "{}");
}

#[test]
fn a_live_lock_is_waited_for_and_an_abandoned_one_taken_over() {
    let (_directory, profile) = profile();
    let lock = profile.state_lock();
    // A Claude Code save in progress: the edit waits, then refuses.
    fs::create_dir(&lock).unwrap();
    assert!(matches!(
        StateLock::acquire(&lock, Duration::from_millis(100)),
        Err(Error::Conflict(_))
    ));
    assert!(lock.is_dir());
    // A lock nobody refreshed past the stale window was abandoned. Only Unix
    // can open a folder to set its time.
    #[cfg(unix)]
    {
        fs::File::open(&lock)
            .unwrap()
            .set_modified(abandoned())
            .unwrap();
        let held = StateLock::acquire(&lock, Duration::from_millis(100)).unwrap();
        drop(held);
        assert!(!lock.exists());
    }
}

#[test]
fn an_old_lock_that_cannot_be_taken_over_is_waited_out() {
    let (_directory, profile) = profile();
    let lock = profile.state_lock();
    // Not Claude's folder lock, and too old to be live: removing it as a
    // folder fails, so the edit refuses at its deadline instead of spinning.
    fs::write(&lock, "").unwrap();
    fs::File::options()
        .write(true)
        .open(&lock)
        .unwrap()
        .set_modified(abandoned())
        .unwrap();
    assert!(matches!(
        StateLock::acquire(&lock, Duration::from_millis(100)),
        Err(Error::Conflict(_))
    ));
    assert!(lock.is_file());
}

fn abandoned() -> std::time::SystemTime {
    std::time::SystemTime::now() - LOCK_STALE - Duration::from_secs(1)
}

#[test]
fn rejections_apply_whatever_either_folders_trust() {
    let document = |root: Value| {
        json!({
            "disabledMcpServers": ["acme-global"],
            "projects": {
                "/srv": {"hasTrustDialogAccepted": true},
                "/srv/acme": root,
                "/srv/acme-feature": {"hasTrustDialogAccepted": false, "disabledMcpjsonServers": ["acme-mail"]},
            },
        })
    };
    // Claude records a new checkout as untrusted before any dialog, and the
    // project may be trusted only through a parent folder, or not at all.
    for root in [
        json!({"hasTrustDialogAccepted": true, "disabledMcpServers": ["acme-db"]}),
        json!({"hasTrustDialogAccepted": false, "disabledMcpServers": ["acme-db"]}),
        json!({"disabledMcpServers": ["acme-db"]}),
    ] {
        let state = State::parse(document(root).to_string().into_bytes()).unwrap();
        assert_eq!(
            state
                .rejected_mcp_servers(&["/srv/acme", "/srv/acme-feature"])
                .unwrap(),
            BTreeSet::from(["acme-db", "acme-global", "acme-mail"].map(String::from))
        );
    }
    let state =
        State::parse(br#"{"projects": {"/srv": {"disabledMcpServers": ["acme-db"]}}}"#.to_vec())
            .unwrap();
    assert!(
        state
            .rejected_mcp_servers(&["/srv/acme"])
            .unwrap()
            .is_empty()
    );
    let malformed = State::parse(br#"{"disabledMcpServers": "acme-db"}"#.to_vec()).unwrap();
    assert!(malformed.rejected_mcp_servers(&[]).is_err());
}
