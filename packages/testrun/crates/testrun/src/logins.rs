//! Website logins this user saved for Testrun: which ones a workflow may use,
//! and how to sign in with one.

#[cfg(test)]
mod tests;
mod window;

use crate::browser::{authentication::Journey, page::Locator};
use crate::drivers::sign_in;
use canonic_connection_kit::{
    credentials::{Broker, Grant, Use},
    setup::{self, App, Login, Saved},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Instant,
};

pub(crate) use window::Windows;

/// Testrun's own logins. The service names existing entries: keep it.
pub(crate) const APP: App = App {
    name: "testrun",
    service: "canonic-testrun-logins",
};
/// Who uses a login in a workflow.
const PRINCIPAL: &str = "workflow";
/// The field that browsers and sites mark for a one-time code.
const CODE: &str = "input[autocomplete=\"one-time-code\"]";

/// This user's saved logins.
pub(crate) fn saved() -> setup::Result<Saved> {
    Saved::for_user(APP)
}

type Open = dyn Fn() -> setup::Result<Saved> + Send + Sync;

/// Where a workflow's logins come from. Nothing is opened until a workflow
/// names one.
#[derive(Clone, Default)]
pub(crate) struct Store(Option<Arc<Open>>);

impl Store {
    pub(crate) fn for_user() -> Self {
        Self(Some(Arc::new(saved)))
    }

    #[cfg(test)]
    pub(crate) fn new(open: impl Fn() -> setup::Result<Saved> + Send + Sync + 'static) -> Self {
        Self(Some(Arc::new(open)))
    }
}

/// The logins one workflow declares, each ready to use on its own site.
pub(crate) struct Logins {
    broker: Broker,
    logins: BTreeMap<String, Login>,
}

impl Logins {
    /// Look up every login before the workflow starts. Asks no password manager
    /// for a password.
    ///
    /// # Errors
    /// Names a login that a person still has to add or review, with the
    /// command for it.
    pub(crate) fn bind(names: &BTreeSet<String>, store: &Store) -> Result<Self, String> {
        let open = store.0.as_ref().ok_or("No saved logins are available")?;
        let saved = open().map_err(|error| error.to_string())?;
        let mut broker = Broker::new(saved.host());
        let mut logins = BTreeMap::new();
        for name in names {
            let (login, credential) = saved.ready(name).map_err(|error| error.to_string())?;
            let origin = login.origin();
            broker
                .bind(name, credential, Use::SignIn { origin })
                .map_err(|error| format!("Cannot use the login `{name}`: {error}"))?;
            logins.insert(name.clone(), login);
        }
        Ok(Self { broker, logins })
    }

    /// A login and a sign-in with it that must finish before `end`. `withhold`
    /// receives the password before it is entered.
    pub(crate) fn request(
        &self,
        name: &str,
        end: Instant,
        withhold: impl FnOnce(&str) + Send + 'static,
    ) -> Option<(&Login, sign_in::Login)> {
        let login = self.logins.get(name)?;
        let grant = self.broker.delegate(name, PRINCIPAL, end).ok()?;
        let mut request = request(login, grant, PRINCIPAL);
        request.withhold = Some(Box::new(withhold));
        Some((login, request))
    }
}

fn request(login: &Login, grant: Grant, principal: &str) -> sign_in::Login {
    sign_in::Login {
        url: login.page().to_owned(),
        journey: journey(login),
        expected_identity: None,
        grant,
        principal: principal.to_owned(),
        withhold: None,
    }
}

/// The steps that a saved login's form needs.
fn journey(login: &Login) -> Journey {
    let css = |selector: &str| Locator::Css {
        selector: selector.to_owned(),
    };
    let first = |locator: Locator| Locator::Nth {
        locator: Box::new(Locator::Visible {
            locator: Box::new(locator),
        }),
        index: 0,
    };
    let form = login.form();
    Journey {
        origin: login.origin(),
        trusted: None,
        username: form.username.as_deref().map(css),
        password: css(&form.password),
        submit: css(&form.submit),
        // A site can show the same text in a menu and in its footer.
        signed_in: first(Locator::Text {
            text: login.signed_in().to_owned(),
            exact: false,
            regex: false,
        }),
        signed_out: css(&form.password),
        failure: None,
        otp: Some(first(css(CODE))),
        otp_submit: Some(first(css(&format!(
            "form:has({CODE}) :is(button:not([type=\"button\"]), input[type=\"submit\"])"
        )))),
        identity: None,
    }
}

/// Why a sign-in stopped, for the person who saved the login. It names only the
/// site, because the rest of an address can hold a token.
pub(crate) fn explain(code: &str, name: &str, login: &Login) -> String {
    let add = format!("`{} credential add {name}`", APP.name);
    let site = login.origin();
    match code {
        "BROWSER_START_FAILED" => "The browser did not start".into(),
        "NAVIGATION_FAILED" => format!("{site} did not load"),
        "NOT_ON_SIGN_IN" => format!(
            "{site} does not show the saved sign-in form, or it already shows `{}` there. If the \
             site changed, run {add}",
            login.signed_in()
        ),
        "BROKER_REFUSED" | "BROKER_TIMEOUT" => format!(
            "The password could not be read. Run `{} credential test {name}`",
            APP.name
        ),
        "MFA_REQUIRED" => "The site asks for a one-time code, and this login has none".into(),
        "ORIGIN_MISMATCH" => {
            format!("The site went to another address. A login works only on {site}")
        }
        "SIGN_IN_OUTCOME_UNKNOWN" => format!(
            "The site does not show `{}` after signing in. Check the password, or run {add}",
            login.signed_in()
        ),
        code => format!("The sign-in stopped ({code})"),
    }
}
