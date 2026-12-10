use super::*;
use std::ffi::OsStr;

fn token(value: &Value) -> String {
    value["value"].as_str().unwrap().to_owned()
}

#[test]
fn a_session_without_a_mode_uses_default_and_writes_nothing() {
    let effective = resolve("claude", "acme-session", None);
    assert_eq!(
        effective,
        Effective {
            mode: Mode::Default,
            notice: None
        }
    );
    assert!(!directory().unwrap().join(FILE).exists());
}

#[test]
fn an_allowing_launch_token_is_claimed_once() {
    let issued = issue("claude", Mode::AllowAsks).unwrap();
    assert_eq!(issued["variable"], TOKEN_ENV);
    let secret = token(&issued);
    let first = resolve("claude", "acme-first", Some(OsStr::new(&secret)));
    assert_eq!(first.mode, Mode::AllowAsks);
    assert!(first.notice.is_none());
    // The same session keeps its mode on later calls without claiming again.
    assert_eq!(
        resolve("claude", "acme-first", Some(OsStr::new(&secret))).mode,
        Mode::AllowAsks
    );
    // A second session presenting the same token stays in default and is told why.
    let second = resolve("claude", "acme-second", Some(OsStr::new(&secret)));
    assert_eq!(second.mode, Mode::Default);
    assert!(second.notice.unwrap().contains("already used"));
    // The refusal is recorded, so the notice is not repeated.
    let again = resolve("claude", "acme-second", Some(OsStr::new(&secret)));
    assert_eq!(again.mode, Mode::Default);
    assert!(again.notice.is_none());
}

#[test]
fn a_claimed_default_token_is_reusable_for_its_own_agent() {
    let secret = token(&issue("claude", Mode::Default).unwrap());
    for session in ["acme-first", "acme-second"] {
        let effective = resolve("claude", session, Some(OsStr::new(&secret)));
        assert_eq!(effective.mode, Mode::Default);
        assert!(effective.notice.is_none(), "{effective:?}");
        assert_eq!(stored("claude", session).unwrap().unwrap().source, "launch");
    }
    let foreign = resolve("codex", "acme-foreign", Some(OsStr::new(&secret)));
    assert!(foreign.notice.unwrap().contains("another agent"));
}

#[test]
fn invalid_foreign_and_forged_tokens_never_loosen_a_session() {
    let issued = issue("codex", Mode::AllowAll).unwrap();
    let secret = token(&issued);
    let foreign = resolve("claude", "acme-foreign", Some(OsStr::new(&secret)));
    assert_eq!(foreign.mode, Mode::Default);
    assert!(foreign.notice.unwrap().contains("another agent"));
    let malformed = resolve("codex", "acme-malformed", Some(OsStr::new("allow-all")));
    assert_eq!(malformed.mode, Mode::Default);
    assert!(malformed.notice.unwrap().contains("malformed"));
    // The right ID with a different secret is unknown, never a claim.
    let (id, _) = parse_token(&secret).unwrap();
    let forged = format!("{TOKEN_PREFIX}.{id}.{}", "0".repeat(64));
    let result = resolve("codex", "acme-forged", Some(OsStr::new(&forged)));
    assert_eq!(result.mode, Mode::Default);
    // The genuine token is still unclaimed for its own agent.
    assert_eq!(
        resolve("codex", "acme-owner", Some(OsStr::new(&secret))).mode,
        Mode::AllowAll
    );
}

#[test]
fn expired_tokens_and_modes_are_retired() {
    let mut ledger = Ledger {
        version: VERSION,
        ..Ledger::default()
    };
    ledger.sessions.insert(
        "old".into(),
        Entry {
            agent: "claude".into(),
            mode: Mode::AllowAsks,
            source: "set".into(),
            set_at: 0,
        },
    );
    ledger.tokens.insert(
        "old".into(),
        Token {
            agent: "claude".into(),
            mode: Mode::DenyAsks,
            digest: String::new(),
            issued: 0,
            expires: TOKEN_LIFETIME,
            claimed: None,
        },
    );
    assert!(prune(&mut ledger, MODE_LIFETIME + TOKEN_LIFETIME));
    assert!(ledger.sessions.is_empty() && ledger.tokens.is_empty());
}

#[test]
fn a_full_ledger_reclaims_other_modes_and_preserves_live_deny_asks() {
    let mut ledger = Ledger {
        version: VERSION,
        ..Ledger::default()
    };
    for index in 0..MAX_SESSIONS as u64 {
        ledger.sessions.insert(
            format!("{index:05}"),
            Entry {
                agent: "claude".into(),
                mode: if index == 1 {
                    Mode::AllowAll
                } else {
                    Mode::DenyAsks
                },
                source: "set".into(),
                set_at: 10 + index,
            },
        );
    }
    reserve_session(&mut ledger, "new").unwrap();
    assert!(!ledger.sessions.contains_key("00001"));
    let retained = ledger.sessions["00000"].clone();
    ledger.sessions.insert("new".into(), retained);
    assert_eq!(ledger.sessions.len(), MAX_SESSIONS);
    assert!(reserve_session(&mut ledger, "another").is_err());
    assert!(ledger.sessions.contains_key("00000"));
    assert!(!prune(&mut ledger, MODE_LIFETIME + 2000));
    assert_eq!(ledger.sessions.len(), MAX_SESSIONS);
}

#[test]
fn a_confirmed_launch_holds_asks_in_a_full_deny_asks_ledger() {
    let secret = token(&issue("claude", Mode::AllowAll).unwrap());
    let oldest = key("claude", "oldest");
    update(|ledger, now| {
        for index in 1..MAX_SESSIONS {
            ledger.sessions.insert(
                format!("orphan-{index}"),
                Entry {
                    agent: "claude".into(),
                    mode: Mode::DenyAsks,
                    source: "launch".into(),
                    set_at: now,
                },
            );
        }
        ledger.sessions.insert(
            oldest.clone(),
            Entry {
                agent: "claude".into(),
                mode: Mode::DenyAsks,
                source: "launch".into(),
                set_at: now - 1,
            },
        );
        Ok(((), true))
    })
    .unwrap();
    let effective = resolve("claude", "new", Some(OsStr::new(&secret)));
    assert_eq!(effective.mode, Mode::DenyAsks);
    assert!(
        effective
            .notice
            .unwrap()
            .contains("could not be checked or recorded")
    );
    let ledger = read(&directory().unwrap()).unwrap();
    assert_eq!(ledger.sessions.len(), MAX_SESSIONS);
    assert!(ledger.sessions.contains_key(&oldest));
    let (id, _) = parse_token(&secret).unwrap();
    assert!(ledger.tokens[id].claimed.is_none());
}

#[test]
fn issuance_preserves_live_claimed_tightening_tokens_at_capacity() {
    let oldest = token(&issue("claude", Mode::DenyAsks).unwrap());
    let (oldest_id, _) = parse_token(&oldest).unwrap();
    update(|ledger, now| {
        ledger.tokens.get_mut(oldest_id).unwrap().claimed = Some(now - 1);
        for index in 1..MAX_TOKENS {
            ledger.tokens.insert(
                format!("fixture-{index}"),
                Token {
                    agent: "claude".into(),
                    mode: Mode::DenyAsks,
                    digest: String::new(),
                    issued: now,
                    expires: now + TOKEN_LIFETIME,
                    claimed: Some(now),
                },
            );
        }
        Ok(((), true))
    })
    .unwrap();
    assert!(issue("claude", Mode::AllowAsks).is_err());
    let ledger = read(&directory().unwrap()).unwrap();
    assert_eq!(ledger.tokens.len(), MAX_TOKENS);
    assert!(ledger.tokens[oldest_id].claimed.is_some());
    update(|ledger, _| {
        for row in ledger.tokens.values_mut() {
            row.claimed = None;
        }
        Ok(((), true))
    })
    .unwrap();
    assert!(issue("claude", Mode::DenyAsks).is_err());
}

#[test]
fn resolve_does_not_apply_an_expired_claimed_tightening_token() {
    let secret = token(&issue("claude", Mode::DenyAsks).unwrap());
    let (id, _) = parse_token(&secret).unwrap();
    update(|ledger, now| {
        ledger.tokens.get_mut(id).unwrap().claimed = Some(now - MODE_LIFETIME);
        Ok(((), true))
    })
    .unwrap();
    let effective = resolve("claude", "acme-new", Some(OsStr::new(&secret)));
    assert_eq!(effective.mode, Mode::Default);
    assert!(effective.notice.unwrap().contains("unknown or expired"));
}

#[test]
fn a_claimed_tightening_token_survives_original_expiry_for_the_mode_lifetime() {
    let mut ledger = Ledger::default();
    let claimed = TOKEN_LIFETIME / 2;
    ledger.tokens.insert(
        "claimed".into(),
        Token {
            agent: "claude".into(),
            mode: Mode::DenyAsks,
            digest: String::new(),
            issued: 0,
            expires: TOKEN_LIFETIME,
            claimed: Some(claimed),
        },
    );
    assert!(!prune(&mut ledger, TOKEN_LIFETIME + TOKEN_RETAIN));
    assert_eq!(
        ledger.tokens["claimed"].valid_until(),
        claimed + MODE_LIFETIME
    );
    assert!(prune(&mut ledger, claimed + MODE_LIFETIME));
    assert!(ledger.tokens.is_empty());
}

#[test]
fn a_session_end_returns_it_to_default() {
    let issued = issue("claude", Mode::DenyAsks).unwrap();
    let secret = token(&issued);
    assert_eq!(
        resolve("claude", "acme-ended", Some(OsStr::new(&secret))).mode,
        Mode::DenyAsks
    );
    end("claude", "acme-ended");
    assert_eq!(resolve("claude", "acme-ended", None).mode, Mode::Default);
}

#[test]
fn unreadable_state_holds_asks_with_or_without_a_launch_token() {
    let dir = directory().unwrap();
    create_private(&dir).unwrap();
    std::fs::write(dir.join(FILE), b"{not json").unwrap();
    let without_token = resolve("claude", "acme-ordinary", None);
    assert_eq!(without_token.mode, Mode::DenyAsks);
    assert!(
        without_token
            .notice
            .unwrap()
            .contains("could not be checked")
    );
    let presented = Some(OsStr::new("slt1.x.y"));
    let with_token = resolve("claude", "acme", presented);
    assert_eq!(with_token.mode, Mode::DenyAsks);
    let notice = with_token.notice.unwrap();
    assert!(notice.contains(TOKEN_ENV) && notice.contains("could not be checked or recorded"));
    let again = resolve("claude", "acme", presented);
    assert_eq!(again.mode, Mode::DenyAsks);
    // The original bytes are kept for inspection.
    assert_eq!(std::fs::read(dir.join(FILE)).unwrap(), b"{not json");
}

fn mcp_context() -> Context {
    let mut context = Context::new("acme".into(), "/acme".into(), "mcp");
    context.agent = Some("claude".into());
    context.session_id = Some("acme-mcp".into());
    context
}

#[test]
fn tightening_applies_at_once_and_loosening_needs_confirmation() {
    let context = mcp_context();
    let tighten = json!({"mode":"deny-asks"});
    assert!(confirmation(&context, &tighten).unwrap().is_none());
    let set_result = set(&context, &tighten, false).unwrap();
    assert_eq!(set_result["mode"], "deny-asks");
    assert_eq!(set_result["previous_mode"], "default");

    let loosen = json!({"mode":"allow-asks"});
    let message = confirmation(&context, &loosen).unwrap().unwrap().message;
    assert!(message.contains("allow-asks"), "{message}");
    // Without the person's answer the mode is unchanged.
    assert!(matches!(
        set(&context, &loosen, false),
        Err(Error::ApprovalRequired)
    ));
    assert_eq!(show(&context, &json!({})).unwrap()["mode"], "deny-asks");
    assert_eq!(set(&context, &loosen, true).unwrap()["mode"], "allow-asks");
    // Switching to the mode already in effect asks nothing.
    assert!(confirmation(&context, &loosen).unwrap().is_none());
    assert_eq!(
        resolve("claude", "acme-mcp", None).mode,
        Mode::AllowAsks,
        "the hook applies the switched mode"
    );
    // Another session is unaffected.
    assert_eq!(resolve("claude", "acme-other", None).mode, Mode::Default);
}

#[test]
fn leaving_deny_asks_for_default_needs_confirmation() {
    // `default` reopens approval routes and, on a host that cannot prompt,
    // applies the agent's default mode, which may be allow-asks. An agent in
    // deny-asks must not be able to return to it alone.
    let context = mcp_context();
    set(&context, &json!({"mode":"deny-asks"}), false).unwrap();
    let back = json!({"mode":"default"});
    assert!(confirmation(&context, &back).unwrap().is_some());
    assert!(matches!(
        set(&context, &back, false),
        Err(Error::ApprovalRequired)
    ));
    assert_eq!(show(&context, &json!({})).unwrap()["mode"], "deny-asks");
    assert_eq!(set(&context, &back, true).unwrap()["mode"], "default");
    // Tightening from an allow mode to default needs none.
    set(&context, &json!({"mode":"allow-all"}), true).unwrap();
    assert!(confirmation(&context, &back).unwrap().is_none());
    assert_eq!(set(&context, &back, false).unwrap()["mode"], "default");
}

#[test]
fn calls_without_an_identified_session_or_with_extra_arguments_are_refused() {
    let mut context = mcp_context();
    context.session_id = None;
    assert!(show(&context, &json!({})).is_err());
    assert!(
        set(
            &mcp_context(),
            &json!({"mode":"allow-all","yes":true}),
            true
        )
        .is_err()
    );
    assert!(set(&mcp_context(), &json!({"mode":"everything"}), true).is_err());
}

#[test]
fn legacy_copilot_launch_token_and_session_mode_survive_id_alignment() {
    let token = issue("copilot-cli", Mode::DenyAsks).unwrap();
    let value = token["value"].as_str().unwrap();
    let (id, _) = parse_token(value).unwrap();
    // Simulate a pre-migration launch token stored under `"copilot"`.
    update(|ledger, _| {
        ledger.tokens.get_mut(id).unwrap().agent = "copilot".into();
        Ok(((), true))
    })
    .unwrap();
    let effective = resolve(
        "copilot-cli",
        "legacy-copilot-token-session",
        Some(std::ffi::OsStr::new(value)),
    );
    assert_eq!(effective.mode, Mode::DenyAsks);
    assert!(effective.notice.is_none(), "{effective:?}");
    end("copilot-cli", "legacy-copilot-token-session");

    // Simulate an in-flight pre-migration session stored under `key("copilot", session)`.
    let session = "legacy-copilot-active-session";
    let legacy = key("copilot", session);
    update(|ledger, now| {
        ledger.sessions.insert(
            legacy.clone(),
            Entry {
                agent: "copilot".into(),
                mode: Mode::DenyAsks,
                source: "set".into(),
                set_at: now,
            },
        );
        Ok(((), true))
    })
    .unwrap();
    assert_eq!(resolve("copilot-cli", session, None).mode, Mode::DenyAsks);
    assert_eq!(
        stored("copilot-cli", session).unwrap().unwrap().mode,
        Mode::DenyAsks
    );
    end("copilot-cli", session);
    assert!(stored("copilot-cli", session).unwrap().is_none());
}
