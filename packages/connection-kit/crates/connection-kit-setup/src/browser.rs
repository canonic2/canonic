//! What the command needs from the application's browser to try out a login.

use crate::{Form, Login, Result};
use canonic_connection_kit_credentials::Grant;

/// The principal of every [`Grant`] passed to [`Window::sign_in`].
pub const PRINCIPAL: &str = "setup";

/// Opens windows for the person who is setting up a login.
pub trait Browser {
    /// Open `page` in a visible window with a new profile, and find its
    /// sign-in form.
    ///
    /// # Errors
    /// Return [`Error::SignIn`](crate::Error::SignIn) with a message for the
    /// person, for example when the page has no password field.
    fn open(&self, page: &str) -> Result<SignInPage>;
}

/// A sign-in page on the person's screen.
pub struct SignInPage {
    pub form: Form,
    /// The text the page shows before signing in.
    pub text: String,
    pub window: Box<dyn Window>,
}

impl SignInPage {
    pub(crate) fn shows(&self, text: &str) -> bool {
        plain(&self.text).contains(&plain(text))
    }
}

/// Spacing and letter case don't count when a page's text is compared.
fn plain(text: &str) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

/// The open window. Close it when this value is dropped.
pub trait Window {
    /// Sign in with the same steps a workflow uses. Take the password from
    /// `grant` and enter it only on [`Login::origin`]. Returns what
    /// [`Self::shows`] says afterwards.
    ///
    /// # Errors
    /// Return [`Error::SignIn`](crate::Error::SignIn) when the site refused the
    /// login or the form could not be sent. Never put a password in a message.
    fn sign_in(&mut self, login: &Login, grant: Grant) -> Result<bool>;

    /// Whether the site shows [`Login::signed_in`] and no sign-in form now. An
    /// error such as "Wrong password" next to the form proves nothing.
    ///
    /// # Errors
    /// Return [`Error::SignIn`](crate::Error::SignIn) when the window is gone,
    /// or when the site continued on another origin.
    fn shows(&mut self, login: &Login) -> Result<bool>;
}
