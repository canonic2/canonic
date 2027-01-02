//! Private browser bootstrap for trusted Rust hosts. No agent can supply
//! source settings, choose the journey or attach to the sign-in document.
use super::{Backend, Browser, RuntimeOptions};
use crate::browser::{
    authentication::{Journey, TrustedLogin, Values, validate_name, validate_status},
    contract::{Engine, Reference, Request},
    page::{Condition, Navigation},
    reply::{Refusal, Reply},
};
use crate::goal::run::browser_session::{Browsers, left};
use canonic_connection_kit::credentials::{Delivery, Grant, Use};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// How long a loaded page may take to show its sign-in form.
pub(crate) const FORM_WAIT: Duration = Duration::from_secs(20);

pub type Session = Browsers<Browser>;
/// Receives a secret once, to keep it out of everything a host reports.
pub type Withhold = Box<dyn FnOnce(&str) + Send>;

#[cfg(all(test, unix))]
mod tests;

/// Host-selected login. Keep the destination and journey outside untrusted test inputs.
pub struct Login {
    pub url: String,
    pub journey: Journey,
    pub expected_identity: Option<String>,
    pub grant: Grant,
    pub principal: String,
    /// Receives the password before it is entered, so a host can hide it in
    /// everything it reports.
    pub withhold: Option<Withhold>,
}

impl Login {
    fn purpose(&self) -> Use {
        Use::SignIn {
            origin: self.journey.origin.clone(),
        }
    }

    fn validate(&self) -> Result<(), Refusal> {
        let origin = &self.journey.origin;
        let url = url::Url::parse(&self.url).map_err(|_| Refusal::new("INVALID_LOGIN_URL"))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.origin().ascii_serialization() != *origin
            || !url.username().is_empty()
            || url.password().is_some()
            || self.journey.trusted.is_some()
        {
            return Err(Refusal::new("INVALID_LOGIN_URL"));
        }
        self.grant
            .check(&self.principal, &self.purpose())
            .map_err(|_| Refusal::new("ACCESS_DENIED"))?;
        if !self.grant.supplies_login() {
            return Err(Refusal::new("LOGIN_PROVIDER_UNSUPPORTED"));
        }
        validate_name(self.grant.alias(), "INVALID_ACCOUNT_NAME").map_err(Refusal::new)?;
        validate_status(&self.journey, self.expected_identity.as_deref()).map_err(Refusal::new)
    }

    fn request(self, page: Reference) -> Request {
        let purpose = self.purpose();
        let destination = purpose.clone();
        let Self {
            mut journey,
            principal,
            grant,
            expected_identity,
            withhold,
            ..
        } = self;
        let account = grant.alias().to_owned();
        let origin = journey.origin.clone();

        let authority = grant.clone();
        let actor = principal.clone();
        journey.trusted = Some(TrustedLogin::new(
            page,
            origin,
            account.clone(),
            move || authority.check(&actor, &destination).is_ok(),
            move |deadline| {
                grant
                    .dispatch(&principal, &purpose, deadline, |delivery| match delivery {
                        Delivery::Login {
                            username,
                            password,
                            otp,
                        } => {
                            if let Some(withhold) = withhold {
                                withhold(password);
                            }
                            Values::login(username, password, otp)
                        }
                        _ => None,
                    })
                    .ok()
                    .flatten()
            },
        ));
        Request::AuthSignIn {
            page,
            broker: String::new(),
            account,
            journey,
            expected_identity,
        }
    }
}

/// Open a fresh headless session and return a blank page in its authenticated
/// context only after closing the login page. The caller owns session cleanup
/// and must restrict access to cookies, diagnostics and state exports.
/// # Errors
/// Rejects mismatched authority, login failures and uncertain page disposal.
/// No automatic retries. Initialize drivers before calling.
pub async fn open(
    login: Login,
    engine: Engine,
    directory: &Path,
    timeout: Duration,
) -> Result<Session, Refusal> {
    open_with(Browser::default(), login, engine, directory, timeout).await
}

async fn open_with<B: Backend<Platform = RuntimeOptions, Output = serde_json::Value>>(
    backend: B,
    login: Login,
    engine: B::Engine,
    directory: &Path,
    timeout: Duration,
) -> Result<Browsers<B>, Refusal> {
    let end = Instant::now() + timeout;
    let mut session = Browsers::new(backend);
    if let Err(failure) = enter(&mut session, "app", login, engine, directory, end).await {
        if session.close().await.is_err() {
            return Err(Refusal::uncertain("BROWSER_CLEANUP_FAILED"));
        }
        return Err(failure);
    }
    Ok(session)
}

/// Forgets the login page unless the sign-in finished. A host drops a sign-in
/// at its deadline, and then no later code here runs.
struct Private<'a, B: Backend> {
    session: &'a mut Browsers<B>,
    name: &'a str,
    finished: bool,
}

impl<B: Backend> Drop for Private<'_, B> {
    fn drop(&mut self) {
        if !self.finished {
            self.session.forget(self.name);
        }
    }
}

/// Start a browser in `session`, sign in and leave `name` on a blank page of
/// the signed-in context. When this fails or is dropped, `name` is not open, so
/// nothing can reach the login page.
pub(crate) async fn enter<B: Backend<Platform = RuntimeOptions, Output = serde_json::Value>>(
    session: &mut Browsers<B>,
    name: &str,
    login: Login,
    engine: B::Engine,
    directory: &Path,
    end: Instant,
) -> Result<(), Refusal> {
    login.validate()?;
    session
        .open(name, engine, directory, left(end))
        .await
        .map_err(|_| Refusal::uncertain("BROWSER_START_FAILED"))?;
    let authority = login.grant.clone();
    let principal = login.principal.clone();
    let purpose = login.purpose();
    let mut private = Private {
        session,
        name,
        finished: false,
    };
    let result = async {
        authenticate(private.session, login, end).await?;
        handoff(private.session, end)
            .await
            .map_err(|failure| Refusal::uncertain(failure.code))?;
        authority
            .check(&principal, &purpose)
            .map_err(|_| Refusal::uncertain("ACCESS_DENIED"))
    }
    .await;
    if result.is_err() {
        // The name is forgotten even when the browser can't confirm that it
        // closed. Closing the session then settles it.
        let _ = private.session.close_page(name).await;
    }
    private.finished = result.is_ok();
    result
}

/// Load the sign-in page in the current page and sign in there.
pub(crate) async fn authenticate<
    B: Backend<Platform = RuntimeOptions, Output = serde_json::Value>,
>(
    session: &Browsers<B>,
    login: Login,
    end: Instant,
) -> Result<(), Refusal> {
    let page = session.page()?;
    session
        .navigate(
            Navigation::Goto {
                url: login.url.clone(),
                wait_until: crate::browser::page::Load::Load,
            },
            left(end),
        )
        .await?;
    // A script can add the form after the page has loaded.
    session
        .request(
            page.connection_id,
            Request::PageWait {
                page,
                frame: None,
                locator: Some(login.journey.signed_out.clone()),
                condition: Condition::Visible {},
            },
            left(end).min(FORM_WAIT),
        )
        .await
        .map_err(|_| Refusal::new("NOT_ON_SIGN_IN"))?;
    let signed = session
        .request(page.connection_id, login.request(page), left(end))
        .await?;
    if matches!(signed, Reply::Native(result) if result["action"] == "signed_in") {
        Ok(())
    } else {
        Err(Refusal::uncertain("SIGN_IN_OUTCOME_UNKNOWN"))
    }
}

/// Close the login page and give its name to a new page.
async fn handoff<B: Backend<Platform = RuntimeOptions, Output = serde_json::Value>>(
    session: &mut Browsers<B>,
    end: Instant,
) -> Result<(), Refusal> {
    let refused = || Refusal::uncertain("PRIVATE_PAGE_NOT_CLOSED");
    let private = session.page()?;
    let connection = private.connection_id;
    let Reply::Native(contexts) = session
        .request(connection, Request::ContextList {}, left(end))
        .await?
    else {
        return Err(refused());
    };
    let Some([item]) = contexts["items"].as_array().map(Vec::as_slice) else {
        return Err(refused());
    };
    let context = serde_json::from_value(item["reference"].clone()).map_err(|_| refused())?;
    let Reply::Native(created) = session
        .request(
            connection,
            Request::PageCreate {
                context,
                select: true,
            },
            left(end),
        )
        .await?
    else {
        return Err(refused());
    };
    let clean = serde_json::from_value(created["page"].clone()).map_err(|_| refused())?;
    session
        .request(connection, Request::PageClose { page: private }, left(end))
        .await
        .map_err(|_| refused())?;
    let remaining = session
        .request(connection, Request::PageList {}, left(end))
        .await?;
    if !matches!(remaining, Reply::Pages(pages) if pages == [clean])
        || !session.replace(private, clean)
    {
        return Err(refused());
    }
    Ok(())
}
