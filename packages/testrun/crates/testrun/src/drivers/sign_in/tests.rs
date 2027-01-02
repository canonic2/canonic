//! A fixture vendor and a synthetic private page, with no desktop login or browser.
use super::*;
use crate::browser::{
    authentication::{self, Pages},
    page::{Action, Condition},
    session::Error,
};
use canonic_connection_kit::{
    credentials::{Broker, Credential},
    providers::Host,
};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc};
use tokio::time::Instant as Deadline;
use uuid::Uuid;

struct Profile(PathBuf);
impl Host for Profile {
    fn home(&self, _: &str) -> Option<PathBuf> {
        Some(self.0.clone())
    }
}

const SITE: &str = "https://app.example.com";
struct Page {
    frame: Reference,
    accepted: bool,
    private: bool,
    signed_in: bool,
}

impl Pages for Page {
    fn main_document(
        &mut self,
        _page: Reference,
        _deadline: Deadline,
    ) -> authentication::DocumentRead<'_> {
        Box::pin(async move { Ok((SITE.to_owned(), self.frame)) })
    }
    fn run(
        &mut self,
        request: Request,
        _: Deadline,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Value, Error>> + Send + '_>> {
        Box::pin(async move {
            match request {
                Request::PageWait {
                    locator: Some(selector),
                    condition,
                    ..
                } => {
                    let visible =
                        (selector.selector().unwrap() == "css=#success") == self.signed_in;
                    if visible == matches!(condition, Condition::Visible {}) {
                        Ok(json!({}))
                    } else {
                        Err("CONDITION_TIMEOUT".into())
                    }
                }
                Request::PageAction { frame, action, .. } => {
                    assert!(self.private && frame == Some(self.frame));
                    match action {
                        Action::Fill { value } => self.accepted = value == "synthetic-private",
                        Action::Click {} => self.signed_in = self.accepted,
                        _ => panic!("unapproved input"),
                    }
                    Ok(json!({}))
                }
                _ => panic!("unexpected page request"),
            }
        })
    }
    fn secret_policy(&mut self, _: Reference) -> Result<(), Error> {
        Ok(())
    }
    fn withhold_request_bodies(&mut self, page: Reference) -> Result<Reference, Error> {
        self.private = true;
        Ok(page)
    }
    fn release_request_bodies(
        &mut self,
        _: Reference,
    ) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        self.private = false;
        Box::pin(async {})
    }
}

/// A login from a made-up password manager in `dir`. Keep the broker alive.
fn login(dir: &Path) -> (Broker, Login) {
    let op = dir.join("op");
    fs::write(&op, "#!/bin/sh\nprintf synthetic-private\n").unwrap();
    fs::set_permissions(&op, fs::Permissions::from_mode(0o700)).unwrap();
    let credential: Credential = serde_json::from_value(json!({"type":"login","password":{
        "kind":"1password-cli","account":"acme","reference":"op://vault/user/password","executable":op
    }})).unwrap();
    let mut broker = Broker::new(Arc::new(Profile(dir.to_owned())));
    broker
        .bind(
            "staff",
            credential,
            Use::SignIn {
                origin: SITE.into(),
            },
        )
        .unwrap();
    let grant = broker
        .delegate("staff", "qa", Instant::now() + Duration::from_secs(10))
        .unwrap();
    let journey = serde_json::from_value(json!({"origin":SITE,
        "password":{"kind":"css","selector":"#password"},"submit":{"kind":"css","selector":"#submit"},
        "signedIn":{"kind":"css","selector":"#success"},"signedOut":{"kind":"css","selector":"#login"}})).unwrap();
    let login = Login {
        url: format!("{SITE}/login"),
        journey,
        expected_identity: None,
        grant,
        principal: "qa".into(),
        withhold: None,
    };
    (broker, login)
}

fn again(login: &Login, withhold: Option<Withhold>) -> Login {
    Login {
        url: login.url.clone(),
        journey: login.journey.clone(),
        expected_identity: None,
        grant: login.grant.clone(),
        principal: login.principal.clone(),
        withhold,
    }
}

fn fixture(scenario: Scenario) -> Fixture {
    Fixture {
        scenario,
        closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
    }
}

/// In a host's own session, no step or report can read the login page.
#[tokio::test]
async fn a_failed_or_dropped_sign_in_leaves_no_page_to_read() {
    let dir = tempfile::tempdir().unwrap();
    let (_broker, login) = login(dir.path());
    for scenario in [Scenario::Handoff, Scenario::Stuck] {
        let mut session = Browsers::new(fixture(scenario));
        let end = Instant::now() + Duration::from_secs(5);
        let attempt = enter(
            &mut session,
            "bank",
            again(&login, None),
            (),
            dir.path(),
            end,
        );
        // A step's deadline drops the sign-in that never answers.
        let result = tokio::time::timeout(Duration::from_secs(1), attempt).await;
        assert!(!matches!(result, Ok(Ok(()))));
        assert_eq!(result.is_err(), matches!(scenario, Scenario::Stuck));
        assert!(session.page().is_err() && !session.select("bank"));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn approved_login_stays_in_the_private_browser_worker() {
    let dir = tempfile::tempdir().unwrap();
    let (_broker, mut login) = login(dir.path());
    login.validate().unwrap();
    let approved = std::mem::replace(&mut login.url, "https://other.example.com".into());
    assert!(login.validate().is_err());
    login.url = approved;
    let target = Reference {
        connection_id: Uuid::new_v4(),
        id: Uuid::new_v4(),
        generation: Uuid::new_v4(),
    };
    let mut page = Page {
        frame: target,
        accepted: false,
        private: false,
        signed_in: false,
    };
    for scenario in [Scenario::Startup, Scenario::Handoff, Scenario::Success] {
        let backend = fixture(scenario);
        let (sender, withheld) = std::sync::mpsc::channel();
        let withhold = move |password: &str| sender.send(password.to_owned()).unwrap();
        let result = open_with(
            backend.clone(),
            again(&login, Some(Box::new(withhold))),
            (),
            dir.path(),
            Duration::from_secs(5),
        )
        .await;
        match scenario {
            Scenario::Success => {
                let mut session = result.expect("fresh page");
                assert_eq!(session.current(), Some("app"));
                assert_eq!(session.pages().count(), 1);
                session.close().await.unwrap();
            }
            stage => {
                let failure = result.err().expect("refused");
                assert!(failure.uncertain && !failure.replaced());
                assert_eq!(
                    failure.code,
                    match stage {
                        Scenario::Startup => "BROWSER_CLEANUP_FAILED",
                        _ => "STALE_REFERENCE",
                    }
                );
            }
        }
        assert!(backend.closed.load(std::sync::atomic::Ordering::SeqCst));
        let reached_form = !matches!(scenario, Scenario::Startup);
        assert_eq!(
            withheld.try_recv().ok().as_deref(),
            reached_form.then_some("synthetic-private")
        );
    }

    let request = login.request(target);
    assert!(!serde_json::to_string(&request).unwrap().contains("op://"));
    let result =
        authentication::execute(&mut page, request, Deadline::now() + Duration::from_secs(5))
            .await
            .unwrap();
    assert!(page.signed_in && !page.private);
    assert_eq!(result["action"], "signed_in");
    assert!(!result.to_string().contains("synthetic-private"));
}

#[derive(Clone, Copy)]
enum Scenario {
    Startup,
    Handoff,
    /// The browser never answers the sign-in.
    Stuck,
    Success,
}

#[derive(Clone)]
struct Fixture {
    scenario: Scenario,
    closed: Arc<std::sync::atomic::AtomicBool>,
}
fn reference(connection_id: Uuid, n: u128) -> Reference {
    Reference {
        connection_id,
        id: Uuid::from_u128(n),
        generation: Uuid::from_u128(1),
    }
}
impl Backend for Fixture {
    type Engine = ();
    type Platform = RuntimeOptions;
    type Output = Value;
    type Artifact = PathBuf;
    type Receipt = std::sync::Mutex<Option<Reply<Value, PathBuf>>>;
    async fn connect(&self, _: &str, _: &Path, _: Uuid, _: ()) -> crate::error::Result<()> {
        Ok(())
    }
    async fn ready(
        &self,
        _: &str,
        id: Uuid,
        _: Duration,
    ) -> crate::error::Result<Option<Reference>> {
        if matches!(self.scenario, Scenario::Startup) {
            return Err(crate::error::Error::new("UNAVAILABLE", "fixture"));
        }
        Ok(Some(reference(id, 1)))
    }
    async fn submit(
        &self,
        _: &str,
        id: Uuid,
        request: Request,
        timeout: Duration,
    ) -> Result<Self::Receipt, Refusal> {
        Ok(std::sync::Mutex::new(Some(match request {
            Request::PageNavigate { .. } | Request::PageWait { .. } | Request::PageClose { .. } => {
                Reply::Done
            }
            Request::AuthSignIn { .. } if matches!(self.scenario, Scenario::Stuck) => {
                return std::future::pending().await;
            }
            login @ Request::AuthSignIn { .. } => {
                let mut page = Page {
                    frame: reference(id, 3),
                    accepted: false,
                    private: false,
                    signed_in: false,
                };
                Reply::Native(
                    authentication::execute(&mut page, login, Deadline::now() + timeout)
                        .await
                        .unwrap(),
                )
            }
            Request::ContextList {} => {
                Reply::Native(json!({"items":[{"reference":reference(id,2)}]}))
            }
            Request::PageCreate { .. } => Reply::Native(json!({"page":reference(id,4)})),
            Request::PageList {} if matches!(self.scenario, Scenario::Handoff) => {
                return Err(Refusal::new("STALE_REFERENCE"));
            }
            Request::PageList {} => Reply::Pages(vec![reference(id, 4)]),
            _ => panic!("unexpected browser operation"),
        })))
    }
    async fn poll(
        &self,
        _: &str,
        receipt: &Self::Receipt,
        _: Duration,
    ) -> Result<Option<Reply<Value, PathBuf>>, Refusal> {
        Ok(receipt.lock().unwrap().take())
    }
    async fn dialogs(
        &self,
        _: &str,
        _: Reference,
    ) -> Result<Vec<crate::browser::reply::Dialog>, Refusal> {
        Ok(vec![])
    }
    fn dialog_response(_: bool, _: Option<String>) -> crate::browser::contract::CallbackResponse {
        unreachable!()
    }
    fn active(&self, _: &str) -> bool {
        !self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn close_connection(&self, _: &str, _: Uuid) -> crate::error::Result<()> {
        Err(crate::error::Error::new("UNAVAILABLE", "lost disconnect"))
    }
    async fn close(&self, _: &str) -> crate::error::Result<()> {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        if matches!(self.scenario, Scenario::Startup) {
            return Err(crate::error::Error::new("UNAVAILABLE", "lost cleanup"));
        }
        Ok(())
    }
}
