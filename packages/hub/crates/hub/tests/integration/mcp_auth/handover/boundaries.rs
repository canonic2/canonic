use super::*;

#[test]
#[ignore = "native idle-lifetime boundary through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_empty_source_keeps_accepted_preparation_alive() {
    let h = fixture();
    let source = identity(&h);
    let id = "empty-source";
    checkpoint(&h, id, "prepared", "pause");
    control(&h, &source, "auth_handover_prepare", selection(&h, id));
    wait_checkpoint(&h, id, "prepared");
    // Cross the real ten-second empty grace while preparation is accepted but
    // the serving gate has not yet quiesced. This is an intentional clock test.
    thread::sleep(Duration::from_secs(11));
    assert_eq!(identity(&h).manager_id, source.manager_id);
    fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
    wait_successor(&h, &source);
    assert_eq!(h.auth.authorize_count(), 0);
}

fn wait_deferred(h: &Harness, source: &Identity) {
    let until = Instant::now() + WAIT;
    loop {
        let history = control(h, source, "auth_handover_status", Value::Null);
        if history["attempts"]
            .as_array()
            .expect("fixture wait deferred")
            .last()
            .expect("fixture wait deferred")["phase"]
            == "deferred"
        {
            return;
        }
        assert!(Instant::now() < until, "{history}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn failed_commit_before_rename(stage: &str) {
    let h = fixture();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let source = identity(&h);
    let id = format!("commit-{stage}");
    let initial = if stage == "publication_opening" {
        "prepared"
    } else {
        "fenced"
    };
    checkpoint(&h, &id, initial, "pause");
    control(&h, &source, "auth_handover_prepare", selection(&h, &id));
    wait_checkpoint(&h, &id, initial);
    if initial == "prepared" {
        // Preparation has its own budget. Cross the old fixture's five-second
        // allowance deliberately; it must not consume the activation window.
        thread::sleep(Duration::from_secs(6));
        checkpoint(&h, &id, "fenced", "pause");
        wait_checkpoint(&h, &id, "fenced");
    }
    // The original 35-second activation budget starts at fencing, not at the
    // initial trigger. Keep the same five-second allowance for lease teardown.
    let until = Instant::now() + Duration::from_secs(40);
    checkpoint(&h, &id, stage, "fail");
    for suffix in ["run", "run/w", "run/c", "run/t"] {
        wait_unleased(&h, suffix, until);
    }
    let barrier: Value = serde_json::from_slice(
        &fs::read(h.user_dir().join("run/auth-handover.json"))
            .expect("fixture failed commit before rename"),
    )
    .expect("fixture failed commit before rename");
    assert_eq!(barrier["phase"], "preparing");
    assert!(
        !h.user_dir().join("run/auth-fault.json").exists(),
        "selected publication fault was not reached"
    );
    h.headers();
    assert_eq!(
        h.echo(
            &tokens.access,
            &session,
            "cold recovery after failed commit"
        )
        .status,
        200
    );
    assert_eq!(h.auth.authorize_count(), 1);
    assert_eq!(h.auth.reused_refresh_tokens(), 0);
    assert_eq!(h.mcp.initializations(), 1);
}

macro_rules! publication_fault {
    ($name:ident, $stage:literal) => {
        #[test]
        #[ignore = "native pre-publication loss through scripts/check-auth-handover.mjs"]
        fn $name() {
            failed_commit_before_rename($stage);
        }
    };
}
publication_fault!(
    auth_handover_independent_releases_commit_open_failure_stays_fenced,
    "publication_opening"
);
publication_fault!(
    auth_handover_independent_releases_commit_write_failure_stays_fenced,
    "publication_writing"
);
publication_fault!(
    auth_handover_independent_releases_commit_sync_failure_stays_fenced,
    "publication_file_syncing"
);
publication_fault!(
    auth_handover_independent_releases_commit_after_sync_failure_stays_fenced,
    "publication_file_synced"
);
publication_fault!(
    auth_handover_independent_releases_commit_rename_failure_stays_fenced,
    "publication_renaming"
);

#[test]
#[ignore = "native image revalidation through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_changed_candidate_image_refuses_before_fence() {
    let h = fixture();
    let (_, tokens) = h.first_login();
    let session = h.initialize(&tokens.access);
    let candidate = h.dir.join(if cfg!(windows) {
        "candidate.exe"
    } else {
        "candidate"
    });
    fs::copy(&binaries()[1], &candidate).unwrap();
    let source = identity(&h);
    let id = "changed-image";
    checkpoint(&h, id, "exported", "pause");
    control(
        &h,
        &source,
        "auth_handover_prepare",
        selection_for(&h, id, &candidate),
    );
    wait_checkpoint(&h, id, "exported");
    let replacement = h.dir.join("replacement-image");
    fs::copy(&binaries()[2], &replacement).unwrap();
    // Replace the path, leaving the already running standby's image untouched.
    fs::rename(&candidate, h.dir.join("running-image")).unwrap();
    fs::rename(&replacement, &candidate).unwrap();
    fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
    wait_deferred(&h, &source);
    assert_eq!(identity(&h).manager_id, source.manager_id);
    assert_eq!(
        h.echo(&tokens.access, &session, "changed image refused")
            .status,
        200
    );
    assert_eq!(h.auth.authorize_count(), 1);
}

#[test]
#[ignore = "native endpoint rebinding through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_foreign_listener_receives_no_probe_or_request_bytes() {
    let h = fixture();
    h.first_login();
    let source = identity(&h);
    let id = "foreign-listener";
    checkpoint(&h, id, "prepared", "pause");
    control(&h, &source, "auth_handover_prepare", selection(&h, id));
    wait_checkpoint(&h, id, "prepared");
    let root = Root::explicit(h.user_dir().join("run/t")).unwrap();
    let wire = canonic_supervisor_kit::endpoint::connect(&root, true, WAIT).unwrap();
    kill(canonic_supervisor_kit::endpoint::peer_pid(&wire).unwrap());
    drop(wire);
    let until = Instant::now() + WAIT;
    let squatter = loop {
        match TcpListener::bind(("127.0.0.1", h.port)) {
            Ok(listener) => break listener,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("foreign fixture bind failed: {error}"),
        }
    };
    squatter.set_nonblocking(true).unwrap();
    fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
    let began = Instant::now();
    let output = h.hub_command(&["mcp", "auth", "headers"]);
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    assert!(began.elapsed() < Duration::from_secs(11));
    assert!(
        squatter
            .accept()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
    );
}

#[test]
#[ignore = "native explicit-drain race through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_drain_preempts_preparation_but_cannot_cross_fence() {
    for stage in ["prepared", "fenced"] {
        let h = fixture();
        let (_, tokens) = h.first_login();
        let session = h.initialize(&tokens.access);
        let source = identity(&h);
        let id = format!("drain-{stage}");
        checkpoint(&h, &id, stage, "pause");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        wait_checkpoint(&h, &id, stage);
        let reply = client::control(
            &Root::explicit(h.user_dir().join("run")).unwrap(),
            &Control {
                control_version: 1,
                request_id: "explicit-drain".into(),
                requires: vec![],
                manager_id: Some(source.manager_id.clone()),
                action: "drain".into(),
                arguments: Value::Null,
            },
            &client::Options::default(),
        );
        fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
        if stage == "fenced" {
            assert!(matches!(
                reply,
                Err(canonic_supervisor_kit::Error::Draining)
            ));
        } else {
            assert!(reply.unwrap().code.is_none());
        }
        if stage == "fenced" {
            wait_successor(&h, &source);
        } else {
            let until = Instant::now() + Duration::from_secs(40);
            for suffix in ["run", "run/w", "run/c", "run/t"] {
                wait_unleased(&h, suffix, until);
            }
            h.headers();
        }
        assert_eq!(
            h.echo(&tokens.access, &session, "drain boundary").status,
            200
        );
        assert_eq!(h.auth.authorize_count(), 1);
        assert_eq!(h.auth.reused_refresh_tokens(), 0);
    }
}

#[test]
#[ignore = "native auth history fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_history_refuses_changed_inputs_and_stale_revisions() {
    let h = fixture();
    h.first_login();
    let source = identity(&h);
    let id = "history-admission";
    let selected = selection(&h, id);
    let mut stale = selected.clone();
    stale["revision"] = json!(999);
    assert!(
        control_reply(&h, &source, "auth_handover_prepare", stale)
            .unwrap()
            .code
            .is_some()
    );
    checkpoint(&h, id, "prepared", "pause");
    control(&h, &source, "auth_handover_prepare", selected.clone());
    wait_checkpoint(&h, id, "prepared");
    assert_eq!(
        control(&h, &source, "auth_handover_prepare", selected.clone())["id"],
        id
    );
    for field in ["candidate", "build", "fingerprint"] {
        let mut changed = selected.clone();
        changed[field] = if field == "candidate" {
            json!(binaries()[2])
        } else {
            json!("different")
        };
        assert!(
            control_reply(&h, &source, "auth_handover_prepare", changed)
                .unwrap()
                .code
                .is_some()
        );
    }
    let mut join = selected.clone();
    join["id"] = json!("joining-attempt");
    assert_eq!(
        control(&h, &source, "auth_handover_prepare", join.clone())["id"],
        id
    );
    join["fingerprint"] = json!("unknown-reader");
    assert!(
        control_reply(&h, &source, "auth_handover_prepare", join)
            .unwrap()
            .code
            .is_some()
    );
    fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
    let successor = wait_successor(&h, &source);
    let history = control(&h, &successor, "auth_handover_status", Value::Null);
    assert_eq!(history["attempts"].as_array().unwrap().len(), 1);
    assert_eq!(history["attempts"][0]["id"], id);
    assert_eq!(history["attempts"][0]["phase"], "active");
    assert!(
        control_reply(&h, &source, "auth_handover_prepare", selected)
            .unwrap()
            .code
            .is_some()
    );
}

#[test]
#[ignore = "native candidate-loss fixture through scripts/check-auth-handover.mjs"]
fn auth_handover_independent_releases_candidate_loss_before_commit_preserves_source() {
    for stage in ["prepared", "exported"] {
        let h = fixture();
        let (_, tokens) = h.first_login();
        let session = h.initialize(&tokens.access);
        let source = identity(&h);
        let id = format!("standby-loss-{stage}");
        checkpoint(&h, &id, stage, "pause");
        control(&h, &source, "auth_handover_prepare", selection(&h, &id));
        wait_checkpoint(&h, &id, stage);
        let candidate = Root::explicit(h.user_dir().join("run/c")).unwrap();
        let wire = canonic_supervisor_kit::endpoint::connect(&candidate, true, WAIT).unwrap();
        kill(canonic_supervisor_kit::endpoint::peer_pid(&wire).unwrap());
        drop(wire);
        fs::remove_file(h.user_dir().join("run/auth-fault.json")).unwrap();
        let until = Instant::now() + WAIT;
        loop {
            let history = control(&h, &source, "auth_handover_status", Value::Null);
            if history["attempts"].as_array().unwrap().last().unwrap()["phase"] == "deferred" {
                break;
            }
            assert!(Instant::now() < until, "{history}");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(identity(&h).manager_id, source.manager_id);
        assert_eq!(h.echo(&tokens.access, &session, "standby lost").status, 200);
        assert_eq!(h.auth.authorize_count(), 1);
        assert_eq!(h.mcp.initializations(), 1);
    }
}
