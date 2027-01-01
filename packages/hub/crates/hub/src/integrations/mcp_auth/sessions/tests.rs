//! In-process session tests against the fixture authorization and MCP servers,
//! with an in-process credential store whose failures the tests control.
mod handover;
mod managed_catalog;

#[allow(dead_code, reason = "these tests use part of the fixture's controls")]
#[path = "../../../../tests/integration/mcp_fixtures/authorization.rs"]
mod authorization;
#[allow(dead_code, reason = "these tests use part of the fixture's controls")]
#[path = "../../../../tests/integration/mcp_fixtures/mcp_server.rs"]
mod mcp_server;

use super::*;
use crate::integrations::mcp_auth::home::{Home, Overrides};
use crate::integrations::mcp_auth::key::{Adapter, canonical_resource};
use crate::integrations::mcp_auth::record::Records;
use crate::integrations::mcp_auth::store::{Failures, Memory};
use authorization::AuthorizationServer;
use mcp_server::McpServer;
use std::time::Instant;

const PROJECT: &str = "3f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";
const OTHER: &str = "0f9c2a7e-5b1d-4e8a-9c64-0d2f71b8a913";
const WAIT: Duration = Duration::from_secs(20);
/// Where the fixture sends the browser back; nothing needs to listen there,
/// because the test reads the code from the redirect.
const CALLBACK: &str = "http://127.0.0.1:9/callback";

#[test]
fn login_pages_finish_and_bind_project_filters() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    for name in ["one", "two", "three", "four"] {
        fixture.login(&sessions, &fixture.key(name, Some(PROJECT)));
    }
    let projects = vec![PROJECT.to_owned()];
    let mut page = crate::features::pagination::Arguments {
        cursor: None,
        limit: Some(2),
    };
    let first = sessions.page(&page, Some(&projects), false).unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    page.cursor = first["next_cursor"].as_str().map(str::to_owned);
    let second = sessions.page(&page, Some(&projects), false).unwrap();
    assert_eq!(second["items"].as_array().unwrap().len(), 2);
    assert!(second["next_cursor"].is_null());
    let ids: std::collections::BTreeSet<_> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second["items"].as_array().unwrap())
        .map(|item| item["key"]["client_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 4);
    assert_eq!(
        sessions.page(&page, None, false).unwrap_err().code,
        "invalid_cursor"
    );
}

struct Fixture {
    _temp: assert_fs::TempDir,
    home: Home,
    auth: AuthorizationServer,
    mcp: McpServer,
    store: Arc<Memory>,
}

impl Fixture {
    fn new() -> Self {
        let temp = assert_fs::TempDir::new().unwrap();
        let overrides = Overrides {
            user_dir: Some(temp.path().join(".hub")),
            credential_store: Some("memory".into()),
        };
        let home = Home::locate(&overrides).unwrap();
        let auth = AuthorizationServer::start();
        let mcp = McpServer::start(auth.state());
        Self {
            _temp: temp,
            home,
            auth,
            mcp,
            store: Arc::new(Memory::default()),
        }
    }

    /// A manager's sessions over this fixture's records and store.
    fn sessions(&self, settings: Settings) -> Arc<Sessions> {
        self.sessions_with(settings, Admission::new())
    }

    /// Sessions whose manager admission the test also observes.
    fn sessions_with(&self, settings: Settings, admission: Admission) -> Arc<Sessions> {
        Sessions::new(
            Records::new(self.home.clone()),
            Arc::clone(&self.store) as Arc<dyn CredentialStore>,
            settings,
            admission,
            super::super::authority::Authority::fixture(),
        )
    }

    /// The session for the fixture server with a preregistered `client`, which
    /// the fixture accepts under any name.
    fn key(&self, client: &str, project: Option<&str>) -> SessionKey {
        SessionKey {
            resource: canonical_resource(&self.mcp.url()).unwrap(),
            adapter: Adapter::Oauth,
            client_id: Some(client.into()),
            project_id: project.map(Into::into),
        }
    }

    /// Log in remotely as the passthrough does, approving the consent page
    /// and finishing with the code it returns.
    #[expect(
        clippy::unused_self,
        reason = "fixture steps read as methods of the fixture they belong to"
    )]
    fn login(&self, sessions: &Arc<Sessions>, key: &SessionKey) -> SessionKey {
        let remote = sessions.begin_remote(key, CALLBACK).unwrap();
        let (status, location) = authorization::get(&remote.url);
        assert_eq!(status, 302, "the consent page refused the login");
        let location = url::Url::parse(&location.unwrap()).unwrap();
        let code = location
            .query_pairs()
            .find(|(name, _)| name == "code")
            .unwrap()
            .1
            .into_owned();
        sessions.finish_remote(&remote, &code).unwrap();
        key.clone()
    }

    /// Change a stored record, as time passing would.
    fn edit(&self, key: &SessionKey, change: impl FnOnce(&mut Record)) {
        let records = Records::new(self.home.clone());
        let mut record = records.load(&key.id()).unwrap().unwrap();
        change(&mut record);
        records.save(&record).unwrap();
    }
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let until = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn view(sessions: &Sessions, key: &SessionKey) -> View {
    sessions.find(key).expect("session exists")
}

#[test]
fn profile_lookup_finishes_before_new_tokens_are_stored() {
    use std::io::{Read, Write};
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.key("acme-client", Some(PROJECT));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}/userinfo", listener.local_addr().unwrap());
    let store = Arc::clone(&fixture.store);
    let server = thread::spawn(move || {
        let until = Instant::now() + WAIT;
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < until);
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        };
        // On Windows an accepted socket inherits the listener's mode.
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        stream.set_write_timeout(Some(WAIT)).unwrap();
        let mut request = [0; 4096];
        let received = stream.read(&mut request).unwrap();
        assert!(received > 0, "UserInfo lookup must send a request");
        assert_eq!(store.len(), 0, "profile lookup must precede token storage");
        let body = r#"{"name":"Acme Profile"}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    });
    let discovery = oauth::Discovery {
        authorization: record::sample(key.clone()).authorization.unwrap(),
        registration_endpoint: None,
        userinfo_endpoint: Some(endpoint),
        scopes: Vec::new(),
    };
    let client = oauth::Client {
        client_id: "acme-client".into(),
        client_secret: None,
        redirect_uri: CALLBACK.into(),
    };
    let tokens = oauth::Tokens {
        access_token: Zeroizing::new("acme-access".into()),
        refresh_token: None,
        expires_in: None,
        scope: None,
        account: None,
    };
    sessions
        .store_login(&Completed {
            registered: false,
            key: &key,
            client: &client,
            discovery: &discovery,
            tokens: &tokens,
            created: None,
        })
        .unwrap();
    server.join().unwrap();
    assert_eq!(fixture.store.len(), 1);
    assert_eq!(
        view(&sessions, &key).account.as_deref(),
        Some("Acme Profile")
    );
    sessions.stop();
}

#[test]
fn account_labels_from_older_records_are_checked_before_display() {
    let key = SessionKey {
        resource: "https://mcp.example.com/mcp".into(),
        adapter: Adapter::Oauth,
        client_id: Some("acme-client".into()),
        project_id: Some(PROJECT.into()),
    };
    let mut record = record::sample(key);
    record.account = Some("Acme\u{202e}spoof".into());
    assert_eq!(view_of(&record, &Settings::default(), 0).account, None);
    record.account = Some("ليلى".into());
    assert_eq!(
        view_of(&record, &Settings::default(), 0).account.as_deref(),
        Some("ليلى")
    );
    assert_eq!(record.state, State::Ready);
}

#[test]
fn the_next_login_requests_the_challenged_scopes_and_a_repeated_rejection_needs_one() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-client", Some(PROJECT)));
    // A 403 asking for more scope keeps the current login for other requests.
    let challenge = crate::integrations::mcp_auth::oauth::Challenge {
        resource_metadata: None,
        scope: Some("admin".into()),
        error: Some("insufficient_scope".into()),
    };
    sessions.login_needed(&key, Some(challenge), false).unwrap();
    assert!(sessions.bearer(&key).is_ok());
    assert_eq!(
        fixture.auth.authorize_count(),
        1,
        "recording the challenge started a login"
    );
    // The next login requests that scope.
    fixture.login(&sessions, &key);
    assert_eq!(view(&sessions, &key).scopes, ["admin"]);
    // A server that keeps rejecting fresh tokens needs a new login.
    sessions.login_needed(&key, None, true).unwrap();
    assert_eq!(sessions.bearer(&key).err(), Some(Need::Login));
    sessions.stop();
}

#[test]
fn local_grants_refresh_locally_and_reusing_a_replaced_token_revokes_only_that_grant() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-client", Some(PROJECT)));
    let first = sessions.issue(&key, "hub-first").unwrap();
    let second = sessions.issue(&key, "hub-second").unwrap();
    assert_eq!(sessions.authorize(&first.access_token), Some(key.clone()));
    assert_eq!(view(&sessions, &key).grants, 2);
    // A local refresh issues new local tokens without contacting the remote server.
    let refreshed = sessions
        .refresh_grant(&first.refresh_token, "hub-first")
        .unwrap();
    assert_eq!(fixture.auth.refresh_count(), 0);
    assert_eq!(sessions.authorize(&first.access_token), None);
    assert_eq!(
        sessions.authorize(&refreshed.access_token),
        Some(key.clone())
    );
    // Another client cannot use the token, and reuse of the replaced one
    // revokes that grant only.
    assert_eq!(
        sessions
            .refresh_grant(&first.refresh_token, "hub-second")
            .err(),
        Some(GrantError::InvalidGrant)
    );
    assert_eq!(
        sessions.authorize(&refreshed.access_token),
        Some(key.clone())
    );
    assert_eq!(
        sessions
            .refresh_grant(&refreshed.refresh_token, "hub-second")
            .err(),
        Some(GrantError::InvalidGrant)
    );
    assert_eq!(
        sessions
            .refresh_grant(&first.refresh_token, "hub-first")
            .err(),
        Some(GrantError::InvalidGrant)
    );
    assert_eq!(sessions.authorize(&refreshed.access_token), None);
    assert_eq!(sessions.authorize(&second.access_token), Some(key.clone()));
    // Revocation ends a grant; a login that ends ends every grant.
    sessions.revoke_grant(&second.refresh_token).unwrap();
    assert_eq!(sessions.authorize(&second.access_token), None);
    let third = sessions.issue(&key, "hub-third").unwrap();
    sessions.login_needed(&key, None, true).unwrap();
    assert_eq!(sessions.authorize(&third.access_token), None);
    assert_eq!(
        sessions
            .refresh_grant(&third.refresh_token, "hub-third")
            .err(),
        Some(GrantError::InvalidGrant)
    );
    // The records hold digests only.
    let record = Records::new(fixture.home.clone())
        .load(&key.id())
        .unwrap()
        .unwrap();
    let text = serde_json::to_string(&record).unwrap();
    for token in [&first.access_token, &third.refresh_token] {
        assert!(!text.contains(token.as_str()));
    }
}

#[test]
fn local_grants_survive_a_manager_restart() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let key = fixture.login(&before, &fixture.key("acme-client", None));
    let issued = before.issue(&key, "hub-agent").unwrap();
    before.stop();
    let after = fixture.sessions(Settings::default());
    after.load().unwrap();
    assert_eq!(
        view(&after, &key).account.as_deref(),
        Some("Acme Developer")
    );
    assert_eq!(after.authorize(&issued.access_token), Some(key));
}

#[test]
fn requests_that_find_the_token_expired_together_refresh_it_once() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let key = fixture.login(&before, &fixture.key("acme-client", Some(PROJECT)));
    before.stop();
    let now = record::now();
    fixture.edit(&key, |record| {
        record.issued_at = now - 4_000;
        record.expires_at = Some(now - 10);
    });
    let sessions = fixture.sessions(Settings::default());
    sessions.load().unwrap();
    let callers: Vec<_> = (0..8)
        .map(|_| {
            let sessions = Arc::clone(&sessions);
            let key = key.clone();
            thread::spawn(move || sessions.bearer(&key).map(|bearer| bearer.token.to_string()))
        })
        .collect();
    let tokens: Vec<_> = callers
        .into_iter()
        .map(|caller| caller.join().unwrap().unwrap())
        .collect();
    assert_eq!(
        fixture.auth.refresh_count(),
        1,
        "each waiting caller refreshed again"
    );
    assert!(
        tokens.iter().all(|token| token == &tokens[0]),
        "callers got different tokens"
    );
    assert_eq!(fixture.auth.reused_refresh_tokens(), 0);
    assert_eq!(
        view(&sessions, &key).account.as_deref(),
        Some("Acme Developer")
    );
}

#[test]
fn steady_use_reaches_the_record_so_a_restart_sees_it() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-client", None));
    let start = record::now();
    fixture.edit(&key, |record| record.last_used = start);
    sessions.stop();
    let sessions = fixture.sessions(Settings::default());
    sessions.load().unwrap();
    // Requests every five minutes: each is within ten minutes of the one
    // before, but the third is ten minutes after the last written use.
    for minutes in [5, 10, 15] {
        sessions.used_at(&key.id(), start + minutes * 60);
    }
    let records = Records::new(fixture.home.clone());
    let written = records.load(&key.id()).unwrap().unwrap().last_used;
    assert_eq!(
        written,
        start + 10 * 60,
        "steady use never reached the record"
    );
    // A restarted manager sees the recent use, not the start.
    let restarted = fixture.sessions(Settings::default());
    restarted.load().unwrap();
    assert!(view(&restarted, &key).last_used >= start + 10 * 60);
}

/// A token endpoint that is down: it answers every request with 503 and
/// counts the connections it receives. It reads each request whole, because
/// Windows resets a connection closed with unread data and the client can
/// lose the reply.
fn failing_token_endpoint() -> (String, Arc<AtomicUsize>) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/token",
        listener.local_addr().unwrap().port()
    );
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            counted.fetch_add(1, Ordering::SeqCst);
            let _ = authorization::read_request(&mut stream);
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (url, hits)
}

/// A token endpoint that reports each request's arrival, then answers 503 only
/// when the test releases it.
fn stalled_token_endpoint() -> (
    String,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/token",
        listener.local_addr().unwrap().port()
    );
    let (arrived, arrivals) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = authorization::read_request(&mut stream);
            let _ = arrived.send(());
            if released.recv().is_err() {
                return;
            }
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (url, arrivals, release)
}

#[test]
fn a_scheduled_refresh_holds_the_manager_until_it_ends() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let key = fixture.login(&before, &fixture.key("acme-client", Some(PROJECT)));
    before.stop();
    let (endpoint, arrivals, release) = stalled_token_endpoint();
    let now = record::now();
    fixture.edit(&key, |record| {
        record.issued_at = now - 4_000;
        record.expires_at = Some(now - 10);
        if let Some(authorization) = &mut record.authorization {
            authorization.token_endpoint = endpoint.clone();
        }
    });
    let admission = Admission::new();
    let sessions = fixture.sessions_with(Settings::default(), admission.clone());
    sessions.load().unwrap();
    sessions.schedule().unwrap();
    arrivals
        .recv_timeout(Duration::from_secs(20))
        .expect("the scheduled refresh reached the provider");
    // Both the stored login and refresh keep the manager. Only explicit stop
    // may retire stored logins; it must refuse while this refresh is active.
    assert_eq!(admission.snapshot().held, 2);
    assert!(!sessions.retire_stored_if_empty());
    release.send(()).unwrap();
    wait_for("the refresh to release its operation hold", || {
        admission.snapshot().held == 1
    });
    sessions.stop();
}

#[test]
fn a_remote_login_holds_the_manager_until_it_finishes_or_is_dropped() {
    let fixture = Fixture::new();
    let admission = Admission::new();
    let sessions = fixture.sessions_with(Settings::default(), admission.clone());
    let remote = sessions
        .begin_remote(&fixture.key("acme-client", None), CALLBACK)
        .unwrap();
    assert_eq!(admission.snapshot().held, 1);
    drop(remote);
    assert_eq!(admission.snapshot().held, 0);
}

#[test]
fn a_waiting_remote_login_holds_the_manager_until_evicted_or_drained() {
    let fixture = Fixture::new();
    let admission = Admission::new();
    let sessions = fixture.sessions_with(Settings::default(), admission.clone());
    let passthrough = crate::integrations::mcp_auth::passthrough::Passthrough::start(
        0,
        Arc::clone(&sessions),
        Arc::new(crate::integrations::mcp_auth::http::Client::new().unwrap()),
        admission.clone(),
    )
    .unwrap();
    let logins = passthrough.authorization();
    let begin = |project| {
        sessions
            .begin_remote(&fixture.key("acme-client", project), CALLBACK)
            .unwrap()
    };

    // A person may approve hours later: sweeps never end a waiting login.
    let first = begin(None);
    let oldest = first.state.clone();
    logins.wait(first);
    assert_eq!(admission.snapshot().held, 1);
    logins.expire(Instant::now() + Duration::from_hours(24 * 365));
    assert_eq!(logins.waiting(), 1, "a login waits however long it takes");
    assert_eq!(admission.snapshot().held, 1);

    // A full table ends the login that has waited longest, releasing its hold.
    let limit = 16;
    for _ in 1..limit {
        logins.wait(begin(Some(PROJECT)));
    }
    assert_eq!(logins.waiting(), limit);
    let newest = begin(Some(OTHER));
    let newest_state = newest.state.clone();
    logins.wait(newest);
    assert_eq!(logins.waiting(), limit);
    assert!(!logins.is_waiting(&oldest));
    assert!(logins.is_waiting(&newest_state));
    assert_eq!(admission.snapshot().held, limit);

    // A drain stops the listener, so no browser can finish a waiting login.
    passthrough.stop();
    assert_eq!(logins.waiting(), 0);
    assert_eq!(admission.snapshot().held, 0);
    sessions.stop();
}

#[test]
fn requests_do_not_call_a_provider_that_just_failed() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let key = fixture.login(&before, &fixture.key("acme-client", Some(PROJECT)));
    // The access token a server would reject; the failed refresh keeps it.
    let current = before.bearer(&key).unwrap();
    before.stop();
    let (endpoint, hits) = failing_token_endpoint();
    let now = record::now();
    fixture.edit(&key, |record| {
        record.issued_at = now - 4_000;
        record.expires_at = Some(now - 10);
        if let Some(authorization) = &mut record.authorization {
            authorization.token_endpoint = endpoint.clone();
        }
    });
    let sessions = fixture.sessions(Settings::default());
    sessions.load().unwrap();
    assert!(matches!(sessions.bearer(&key), Err(Need::Unavailable(_))));
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // Within the backoff, neither an expired token nor a server rejection
    // contacts the provider again; both answer at once.
    for _ in 0..3 {
        assert!(matches!(sessions.bearer(&key), Err(Need::Unavailable(_))));
    }
    assert!(matches!(
        sessions.rejected(&current),
        Err(Need::Unavailable(_))
    ));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "a request retried during the backoff"
    );
}

#[test]
fn failed_grant_publication_never_returns_new_tokens_or_restores_old_grants() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-publication", Some(PROJECT)));
    let bearer = sessions.bearer(&key).unwrap();
    let grant = sessions.issue(&key, "hub-local").unwrap();
    let record = fixture.home.records().join(format!("{}.json", key.id()));
    let saved = record.with_extension("saved");
    std::fs::rename(&record, &saved).unwrap();
    std::fs::create_dir(&record).unwrap();
    let result = sessions.refresh_grant(&grant.refresh_token, "hub-local");
    assert!(matches!(result, Err(GrantError::Unavailable(_))));
    assert_eq!(sessions.authorize(&grant.access_token), None);
    assert_eq!(
        sessions
            .refresh_grant(&grant.refresh_token, "hub-local")
            .err(),
        Some(GrantError::InvalidGrant)
    );
    assert_eq!(*sessions.bearer(&key).unwrap().token, *bearer.token);
    std::fs::remove_dir(&record).unwrap();
    std::fs::rename(saved, record).unwrap();
    let reopened = fixture.sessions(Settings::default());
    reopened.load().unwrap();
    assert_eq!(*reopened.bearer(&key).unwrap().token, *bearer.token);
    assert_eq!(reopened.authorize(&grant.access_token), None);
    assert_eq!(
        reopened
            .refresh_grant(&grant.refresh_token, "hub-local")
            .err(),
        Some(GrantError::InvalidGrant)
    );
}

#[test]
fn interrupted_local_grant_change_preserves_remote_login_but_discards_local_grants() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-local-intent", Some(PROJECT)));
    let bearer = sessions.bearer(&key).unwrap();
    let grant = sessions.issue(&key, "acme-agent").unwrap();
    sessions
        .records
        .begin(&key.id(), record::Intent::Grants)
        .unwrap();
    let inspected = sessions.records.inspect(&key.id()).unwrap().unwrap();
    assert_eq!(inspected.state, State::Ready);
    assert_eq!(
        inspected.grants,
        [] as [crate::integrations::mcp_auth::record::Grant; 0]
    );
    let reopened = fixture.sessions(Settings::default());
    reopened.load().unwrap();
    assert_eq!(reopened.authorize(&grant.access_token), None);
    assert_eq!(*reopened.bearer(&key).unwrap().token, *bearer.token);
    assert!(reopened.reusable(&key));
    let next = reopened.issue(&key, "acme-agent").unwrap();
    assert_eq!(reopened.authorize(&next.access_token), Some(key));
}

#[test]
fn failed_scope_step_up_preserves_the_working_login_and_local_grants() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-step-up", Some(PROJECT)));
    let before = sessions.bearer(&key).unwrap();
    let grant = sessions.issue(&key, "acme-agent").unwrap();
    let remote = sessions
        .begin_remote(&key, "http://127.0.0.1:1234/callback")
        .unwrap();
    assert!(sessions.finish_remote(&remote, "invalid-code").is_err());
    assert_eq!(*sessions.bearer(&key).unwrap().token, *before.token);
    assert_eq!(sessions.authorize(&grant.access_token), Some(key.clone()));
    assert!(!sessions.records.pending(&key.id()).unwrap());
    let reopened = fixture.sessions(Settings::default());
    reopened.load().unwrap();
    assert_eq!(*reopened.bearer(&key).unwrap().token, *before.token);
    assert_eq!(reopened.authorize(&grant.access_token), Some(key));
}

#[test]
fn lost_refresh_reply_never_reuses_the_consumed_token_after_reopen() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-lost-reply", Some(PROJECT)));
    let bearer = sessions.bearer(&key).unwrap();
    fixture.auth.drop_next_refresh_reply();
    assert_eq!(sessions.rejected(&bearer).err(), Some(Need::Login));
    assert_eq!(fixture.auth.refresh_count(), 1);
    assert!(sessions.records.pending(&key.id()).unwrap());
    let reopened = fixture.sessions(Settings::default());
    reopened.load().unwrap();
    assert_eq!(reopened.bearer(&key).err(), Some(Need::Login));
    assert_eq!(fixture.auth.refresh_count(), 1);
    assert_eq!(fixture.auth.reused_refresh_tokens(), 0);
    fixture.login(&reopened, &key);
    assert!(!reopened.records.pending(&key.id()).unwrap());
    assert!(reopened.bearer(&key).is_ok());
}

#[test]
fn interrupted_refresh_intent_cannot_restore_old_local_grants() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-interrupted", Some(PROJECT)));
    let grant = sessions.issue(&key, "hub-local").unwrap();
    sessions
        .records
        .begin(&key.id(), record::Intent::Refresh)
        .unwrap();
    let reopened = fixture.sessions(Settings::default());
    reopened.load().unwrap();
    assert_eq!(reopened.authorize(&grant.access_token), None);
    assert_eq!(reopened.bearer(&key).err(), Some(Need::Login));
    assert_eq!(fixture.auth.refresh_count(), 0);
}

#[test]
fn a_refresh_whose_tokens_cannot_be_stored_needs_login_and_uses_no_unstored_token() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-client", Some(PROJECT)));
    let bearer = sessions.bearer(&key).unwrap();
    fixture.store.set_failures(Failures {
        fail_writes: true,
        ..Failures::default()
    });
    assert_eq!(sessions.rejected(&bearer).err(), Some(Need::Login));
    assert_eq!(fixture.auth.refresh_count(), 1);
    assert_eq!(sessions.bearer(&key).err(), Some(Need::Login));
    let view = view(&sessions, &key);
    assert_eq!(view.state, State::NeedsLogin);
    assert_eq!(view.last_outcome, Some(Outcome::StoreFailure));
}

#[test]
fn a_restarted_manager_refreshes_expired_sessions_and_marks_lost_ones_without_stopping_others() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let expired = fixture.login(&before, &fixture.key("acme-client", Some(PROJECT)));
    let missing = fixture.login(&before, &fixture.key("acme-client", Some(OTHER)));
    let revoked = fixture.login(&before, &fixture.key("acme-other", None));
    before.stop();
    let now = record::now();
    for key in [&expired, &revoked] {
        fixture.edit(key, |record| {
            record.issued_at = now - 4_000;
            record.expires_at = Some(now - 400);
        });
    }
    fixture.store.delete(&missing.id()).unwrap();
    fixture.auth.revoke_grant_for("acme-other");

    let after = fixture.sessions(Settings::default());
    assert_eq!(after.load().unwrap(), Vec::<String>::new());
    assert_eq!(view(&after, &missing).state, State::NeedsLogin);
    after.schedule().unwrap();
    wait_for("the expired session to refresh", || {
        view(&after, &expired).last_outcome == Some(Outcome::Refreshed)
    });
    wait_for("the revoked session to need login", || {
        view(&after, &revoked).state == State::NeedsLogin
    });
    assert_eq!(view(&after, &expired).state, State::Ready);
    assert!(after.bearer(&expired).is_ok());
    assert_eq!(after.bearer(&revoked).err(), Some(Need::Login));
    after.stop();
}

#[test]
fn api_key_records_from_the_earlier_bridge_are_removed_with_their_stored_key_once() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let key = fixture.login(&before, &fixture.key("acme-client", Some(PROJECT)));
    before.stop();
    // Rewrite the record as the earlier bridge stored an API-key login.
    let path = fixture.home.records().join(format!("{}.json", key.id()));
    let mut earlier: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    earlier["key"]["adapter"] = "secret".into();
    earlier["secret_header"] = serde_json::json!({"header": "X-API-Key"});
    std::fs::write(&path, earlier.to_string()).unwrap();
    assert_eq!(fixture.store.len(), 1);

    fixture.store.set_failures(Failures {
        locked: true,
        ..Failures::default()
    });
    let locked = fixture.sessions(Settings::default());
    let problems = locked.load().unwrap();
    assert!(problems[0].starts_with("Could not remove"), "{problems:?}");
    assert!(
        path.exists(),
        "a refusing store keeps the record for the next start"
    );
    fixture.store.set_failures(Failures::default());

    let after = fixture.sessions(Settings::default());
    let problems = after.load().unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains(&key.resource), "{problems:?}");
    assert!(!path.exists());
    assert_eq!(fixture.store.len(), 0);
    assert_eq!(after.views().len(), 0);
    assert_eq!(
        fixture.sessions(Settings::default()).load().unwrap(),
        Vec::<String>::new()
    );
}

#[test]
fn a_locked_store_leaves_sessions_waiting_until_it_unlocks() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let key = fixture.login(&before, &fixture.key("acme-client", Some(PROJECT)));
    let grant = before.issue(&key, "locked-store-client").unwrap();
    before.stop();
    fixture.store.set_failures(Failures {
        locked: true,
        ..Failures::default()
    });
    let after = fixture.sessions(Settings::default());
    assert_eq!(
        after.load().unwrap().len(),
        1,
        "the locked store is reported"
    );
    assert_eq!(view(&after, &key).state, State::WaitingForStore);
    assert!(matches!(after.bearer(&key), Err(Need::Unavailable(_))));
    assert!(matches!(
        after.authorized_bearer(&key, Some(&grant.access_token), true, true),
        Err(Need::Unavailable(_))
    ));
    assert_eq!(
        after
            .authorized_bearer(&key, Some("invalid"), true, true)
            .err(),
        Some(Need::Login)
    );
    let foreign = fixture.key("acme-client", Some(OTHER));
    assert_eq!(
        after
            .authorized_bearer(&foreign, Some(&grant.access_token), true, true)
            .err(),
        Some(Need::Login)
    );
    fixture.store.set_failures(Failures::default());
    let session = after.session(&key.id()).unwrap();
    after.reload(&session);
    assert_eq!(view(&after, &key).state, State::Ready);
    assert!(after.bearer(&key).is_ok());
    assert!(
        after
            .authorized_bearer(&key, Some(&grant.access_token), true, true)
            .is_ok()
    );
}

#[test]
fn a_waiting_session_reports_the_current_store_failure_until_the_store_answers() {
    let fixture = Fixture::new();
    let before = fixture.sessions(Settings::default());
    let key = fixture.login(&before, &fixture.key("acme-client", Some(PROJECT)));
    assert_eq!(before.store_failure(&key), None);
    before.stop();
    fixture.store.set_failures(Failures {
        unavailable: true,
        ..Failures::default()
    });
    let after = fixture.sessions(Settings::default());
    after.load().unwrap();
    let reported = |expected: &str| {
        let failure = after.store_failure(&key).expect("the failure is reported");
        assert!(failure.contains(expected), "{failure}");
        for refusal in [after.readiness(&key).err(), after.bearer(&key).err()] {
            let Some(Need::Unavailable(text)) = refusal else {
                panic!("a waiting session is temporarily unavailable: {refusal:?}");
            };
            assert!(text.contains(&failure), "{text}");
        }
    };
    reported("no credential store on this host");
    let session = after.session(&key.id()).unwrap();
    fixture.store.set_failures(Failures {
        locked: true,
        ..Failures::default()
    });
    after.reload(&session);
    reported("locked");
    fixture.store.set_failures(Failures::default());
    after.reload(&session);
    assert_eq!(view(&after, &key).state, State::Ready);
    assert_eq!(after.store_failure(&key), None);
}

#[test]
fn a_session_refreshes_before_expiry_with_no_client_using_it() {
    let fixture = Fixture::new();
    let sessions = fixture.sessions(Settings::default());
    let key = fixture.login(&sessions, &fixture.key("acme-client", Some(PROJECT)));
    sessions.stop();
    let now = record::now();
    // 20% of a 4,000 s lifetime is 800 s; 300 s remain, so the refresh is due.
    fixture.edit(&key, |record| {
        record.issued_at = now - 3_700;
        record.expires_at = Some(now + 300);
    });
    let restarted = fixture.sessions(Settings::default());
    restarted.load().unwrap();
    restarted.schedule().unwrap();
    wait_for("the scheduled refresh", || {
        fixture.auth.refresh_count() == 1
    });
    wait_for("the refreshed record", || {
        view(&restarted, &key).last_outcome == Some(Outcome::Refreshed)
    });
    let refreshed = view(&restarted, &key);
    assert!(
        refreshed.next_refresh.unwrap() > now + 300,
        "the next refresh follows the new token"
    );
    assert_eq!(
        refreshed.last_used,
        now.min(refreshed.last_used),
        "refreshes do not count as use"
    );
    restarted.stop();
}

#[test]
fn an_unused_session_is_logged_out_and_revoked() {
    let fixture = Fixture::new();
    let settings = Settings::parse(b"schema_version: 1\nmcp_auth:\n  logout_after: 60s\n").unwrap();
    let sessions = fixture.sessions(settings.clone());
    let key = fixture.login(&sessions, &fixture.key("acme-client", Some(PROJECT)));
    sessions.stop();
    let now = record::now();
    fixture.edit(&key, |record| {
        record.created_at = now - 120;
        record.last_used = now - 120;
    });
    let restarted = fixture.sessions(settings);
    restarted.load().unwrap();
    restarted.schedule().unwrap();
    wait_for("the unused session to be logged out", || {
        restarted.find(&key).is_none()
    });
    // Revocation follows the deletion, on its own thread.
    wait_for("the tokens to be revoked", || {
        !fixture.auth.revoked().is_empty()
    });
    assert_eq!(fixture.store.len(), 0);
    assert!(
        Records::new(fixture.home.clone())
            .load(&key.id())
            .unwrap()
            .is_none()
    );
    assert_eq!(restarted.count().load(Ordering::SeqCst), 0);
    restarted.stop();
}

#[test]
fn a_stale_expiry_cannot_log_out_a_replacement_login_or_recent_use() {
    let fixture = Fixture::new();
    let settings = Settings::parse(b"schema_version: 1\nmcp_auth:\n  logout_after: 60s\n").unwrap();
    let sessions = fixture.sessions(settings);
    let key = fixture.login(&sessions, &fixture.key("acme-client", Some(PROJECT)));
    let old = sessions.session(&key.id()).unwrap();
    fixture.login(&sessions, &key);
    assert!(!sessions.logout_expected(&key, Some(&old)).unwrap());
    let current = sessions.session(&key.id()).unwrap();
    {
        let mut record = lock(&current.record);
        record.created_at = record::now() - 120;
        record.last_used = record.created_at;
    }
    assert!(matches!(sessions.due(&current, record::now()), Due::Logout));
    sessions.used_at(&key.id(), record::now());
    assert!(!sessions.logout_expected(&key, Some(&current)).unwrap());
    assert!(sessions.bearer(&key).is_ok());
    sessions.stop();
}
