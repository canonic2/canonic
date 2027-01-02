//! A visible browser window for the person who adds a login.
use super::{explain, journey, request};
use crate::browser::{
    contract::{Engine, Request},
    evaluation::EvaluationValue,
    page::{Condition, Load, Navigation},
    reply::Reply,
};
use crate::drivers::{
    Browser,
    sign_in::{self, FORM_WAIT},
};
use crate::goal::run::browser_session::Browsers;
use canonic_connection_kit::{
    credentials::Grant,
    setup::{self, Error, Form, Login, PRINCIPAL, SignInPage, Window},
};
use serde::Deserialize;
use serde_json::Value;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::runtime::Handle;

/// Returns the sign-in form that the page shows, as JSON for [`Found`].
const FORM: &str = include_str!("window/form.js");
const PAGE: &str = "login";
const START_WAIT: Duration = Duration::from_secs(60);
const LOAD_WAIT: Duration = Duration::from_secs(30);
const READ_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(250);
/// Ends before the grant that Connection Kit lends for one sign-in.
const SIGN_IN_WAIT: Duration = Duration::from_secs(150);

/// Opens a new browser for every login.
pub(crate) struct Windows;

/// The browser with its own profile, both gone when this is dropped.
struct Tab {
    session: Browsers<Browser>,
    directory: TempDir,
}

/// What the page shows, in the page's own words.
#[derive(Deserialize)]
struct Found {
    form: Option<Form>,
    origin: String,
    path: String,
    text: String,
}

impl setup::Browser for Windows {
    fn open(&self, page: &str) -> setup::Result<SignInPage> {
        let directory = tempfile::tempdir()
            .map_err(|error| Error::SignIn(format!("cannot create a browser profile: {error}")))?;
        let mut tab = Tab {
            session: Browsers::new(Browser::visible()),
            directory,
        };
        let (form, text) = wait(tab.open(page)).map_err(Error::SignIn)?;
        Ok(SignInPage {
            form,
            text,
            window: Box::new(tab),
        })
    }
}

/// Setup asks its questions synchronously, on a thread of Testrun's runtime.
fn wait<T>(work: impl Future<Output = T>) -> T {
    tokio::task::block_in_place(|| Handle::current().block_on(work))
}

impl Tab {
    async fn open(&mut self, page: &str) -> Result<(Form, String), String> {
        self.session
            .open(PAGE, Engine::Chrome, self.directory.path(), START_WAIT)
            .await
            .map_err(|message| format!("cannot open a browser window: {message}"))?;
        let navigation = Navigation::Goto {
            url: page.to_owned(),
            wait_until: Load::Load,
        };
        self.session
            .navigate(navigation, LOAD_WAIT)
            .await
            .map_err(|refusal| format!("{page} did not load ({})", refusal.code))?;
        let origin = url::Url::parse(page)
            .map_err(|_| "the address is not valid")?
            .origin()
            .ascii_serialization();
        // A script can add the form after the page has loaded.
        let end = Instant::now() + FORM_WAIT;
        let mut last = None;
        while Instant::now() < end {
            match self.find().await {
                Some(Found {
                    form: Some(form),
                    origin: shown,
                    text,
                    ..
                }) if shown == origin => return Ok((form, text)),
                Some(found) => last = Some(found),
                // The page can be replaced while it is read.
                None => {}
            }
            tokio::time::sleep(POLL).await;
        }
        Err(match last {
            Some(found) if found.origin != origin && found.form.is_some() => format!(
                "the sign-in form is on another address. Use {}{} as the address of the sign-in \
                 page, with the part after `?` if the site needs it",
                found.origin, found.path
            ),
            _ => format!(
                "{page} shows no form with one password field and a button. Sign-ins that ask \
                 for the username and the password on separate pages aren't supported yet"
            ),
        })
    }

    async fn find(&self) -> Option<Found> {
        let page = self.session.page().ok()?;
        let read = Request::Evaluate {
            scope: page,
            expression: FORM.to_owned(),
            is_function: Some(true),
            argument: EvaluationValue::default(),
            return_handle: false,
        };
        let reply = self
            .session
            .request(page.connection_id, read, READ_WAIT)
            .await;
        found(&reply.ok()?)
    }
}

fn found(reply: &Reply<Value, std::path::PathBuf>) -> Option<Found> {
    let Reply::Native(result) = reply else {
        return None;
    };
    serde_json::from_str(result["value"]["value"].as_str()?).ok()
}

impl Window for Tab {
    fn sign_in(&mut self, login: &Login, grant: Grant) -> setup::Result<bool> {
        let name = grant.alias().to_owned();
        let request = request(login, grant, PRINCIPAL);
        let end = Instant::now() + SIGN_IN_WAIT;
        match wait(sign_in::authenticate(&self.session, request, end)) {
            Ok(()) => self.shows(login),
            Err(refusal) if refusal.code == "SIGN_IN_OUTCOME_UNKNOWN" => Ok(false),
            Err(refusal) => Err(Error::SignIn(explain(&refusal.code, &name, login))),
        }
    }

    fn shows(&mut self, login: &Login) -> setup::Result<bool> {
        let closed = || Error::SignIn("The browser window was closed".into());
        let page = self.session.page().map_err(|_| closed())?;
        let journey = journey(login);
        let form = journey.signed_out.clone();
        let status = Request::AuthStatus {
            page,
            journey,
            expected_identity: None,
        };
        let reply = self
            .session
            .request(page.connection_id, status, READ_WAIT * 2);
        match wait(reply) {
            Ok(Reply::Native(status)) if status["state"] == "signed_in" => {}
            Ok(Reply::Native(status)) if status["state"] == "other_origin" => {
                return Err(Error::SignIn(explain("ORIGIN_MISMATCH", "", login)));
            }
            Ok(Reply::Native(_)) => return Ok(false),
            // The page was too busy to tell, so the person can try again.
            Err(refusal) if refusal.code == "SIGN_IN_STATE_UNDETERMINED" => return Ok(false),
            _ => return Err(closed()),
        }
        // Text such as "Wrong password" appears next to the form.
        let gone = Request::PageWait {
            page,
            frame: None,
            locator: Some(form),
            condition: Condition::Hidden {},
        };
        Ok(wait(self.session.request(page.connection_id, gone, READ_WAIT)).is_ok())
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        // The profile holds a signed-in session, so close the browser before
        // its folder is removed.
        let _ = wait(self.session.close());
    }
}
