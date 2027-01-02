//! Private browser bootstrap for trusted Rust hosts. No agent can supply
//! source settings, choose the journey or attach to the sign-in document.
use super::{Backend, Browser, RuntimeOptions};
use crate::browser::{
    authentication::{Journey, TrustedLogin, Values, validate_name, validate_status},
    contract::{Engine, Reference, Request},
    page::Navigation,
    reply::{Refusal, Reply},
};
use crate::goal::run::browser_session::Browsers;
use canonic_connection_kit::credentials::{Delivery, Grant, Use};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub type Session = Browsers<Browser>;

/// Pin a project login to independently approved provider bindings and origin.
/// The caller chooses the canonical project, account and approved origin from
/// trusted policy. Keep this broker on the controller. This never reads a vault.
/// # Errors
/// Refuses missing, invalid or altered links including changes in optional fields.
pub fn bind_shared(
    broker: &mut canonic_connection_kit::credentials::Broker,
    project: &Path,
    alias: &str,
    approved_origin: &str,
    credential: canonic_connection_kit::credentials::Credential,
) -> Result<(), Refusal> {
    use canonic_connection_kit::credentials::Credential;
    let denied = || Refusal::new("ACCESS_DENIED");
    let links = crate::credential_links::Links::read(project).ok_or_else(denied)?;
    let login = links.logins.get(alias).ok_or_else(denied)?;
    let Credential::Login {
        username,
        password,
        otp,
    } = &credential
    else {
        return Err(denied());
    };
    if login.origin != approved_origin
        || !approved_origin.starts_with("https://")
        || !login.password.matches(password)
        || !same_optional(login.username.as_ref(), username.as_ref())
        || !same_optional(login.otp.as_ref(), otp.as_ref())
    {
        return Err(denied());
    }
    broker
        .bind(
            alias,
            credential,
            Use::SignIn {
                origin: approved_origin.to_owned(),
            },
        )
        .map_err(|_| denied())
}

fn same_optional(
    link: Option<&canonic_connection_kit::providers::shared::ProviderSource>,
    approved: Option<&canonic_connection_kit::providers::Provider>,
) -> bool {
    match (link, approved) {
        (None, None) => true,
        (Some(link), Some(approved)) => link.matches(approved),
        _ => false,
    }
}

#[cfg(all(test, unix))]
mod tests;

/// Host-selected login. Keep the destination and journey outside untrusted test inputs.
pub struct Login {
    pub url: String,
    pub journey: Journey,
    pub expected_identity: Option<String>,
    pub grant: Grant,
    pub principal: String,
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
                        } => Values::login(username, password, otp),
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
    login.validate()?;
    let start = Instant::now();
    let mut session = Browsers::new(backend);
    let result = match session.open("login", engine, directory, timeout).await {
        Ok(()) => bootstrap(&mut session, login, timeout.saturating_sub(start.elapsed())).await,
        Err(_) => Err(Refusal::uncertain("BROWSER_START_FAILED")),
    };
    if let Err(failure) = result {
        if session.close().await.is_err() {
            return Err(Refusal::uncertain("BROWSER_CLEANUP_FAILED"));
        }
        return Err(failure);
    }
    Ok(session)
}

async fn bootstrap<B: Backend<Platform = RuntimeOptions, Output = serde_json::Value>>(
    session: &mut Browsers<B>,
    login: Login,
    timeout: Duration,
) -> Result<(), Refusal> {
    let end = Instant::now() + timeout;
    let left = || end.saturating_duration_since(Instant::now());
    let page = session.page()?;
    let connection = page.connection_id;
    session
        .navigate(
            Navigation::Goto {
                url: login.url.clone(),
                wait_until: crate::browser::page::Load::Load,
            },
            left(),
        )
        .await?;
    let authority = login.grant.clone();
    let principal = login.principal.clone();
    let purpose = login.purpose();
    let signed = session
        .request(connection, login.request(page), left())
        .await?;
    if !matches!(signed, Reply::Native(ref result) if result["action"] == "signed_in") {
        return Err(Refusal::uncertain("SIGN_IN_OUTCOME_UNKNOWN"));
    }
    handoff(session, connection, left)
        .await
        .map_err(|failure| Refusal::uncertain(failure.code))?;
    authority
        .check(&principal, &purpose)
        .map_err(|_| Refusal::uncertain("ACCESS_DENIED"))
}

async fn handoff<B: Backend<Platform = RuntimeOptions, Output = serde_json::Value>>(
    session: &mut Browsers<B>,
    connection: uuid::Uuid,
    left: impl Fn() -> Duration,
) -> Result<(), Refusal> {
    let refused = || Refusal::uncertain("PRIVATE_PAGE_NOT_CLOSED");
    let Reply::Native(contexts) = session
        .request(connection, Request::ContextList {}, left())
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
            left(),
        )
        .await?
    else {
        return Err(refused());
    };
    let clean = serde_json::from_value(created["page"].clone()).map_err(|_| refused())?;
    session.attach("app", clean).map_err(|_| refused())?;
    session.close_page("login").await.map_err(|_| refused())?;
    let remaining = session
        .request(connection, Request::PageList {}, left())
        .await?;
    if !matches!(remaining, Reply::Pages(pages) if pages == [clean]) || !session.select("app") {
        return Err(refused());
    }
    Ok(())
}
