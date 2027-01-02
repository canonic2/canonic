//! Keeps each login's settings beside this computer's approval of them.

use crate::{
    Error, Result,
    login::{BITWARDEN_SESSION, Login, Source},
    manager::STORE,
};
use canonic_connection_kit_credentials::Credential;
use canonic_connection_kit_providers as providers;
use canonic_connection_kit_store::{self as store, ENTRY_BYTES, Entries, StoreError};
use canonic_storage_kit::{self as storage, PageLimit, Storage};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use zeroize::Zeroizing;

const FOLDER: &str = "logins";
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Keeps the name that [`typed_entry`] builds within the 128 bytes a provider
/// accepts.
const MAX_NAME: usize = 48;

/// The application whose logins these are. Logins are never shared between
/// applications.
#[derive(Clone, Copy, Debug)]
pub struct App {
    /// Names the application's folders and its command, such as `acme`.
    pub name: &'static str,
    /// Names its entries in the system credential store. Keep it the same
    /// between releases, and use it for nothing else.
    pub service: &'static str,
}

/// Whether a saved login can be used on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Its settings are the ones approved here.
    Ready,
    /// Its settings were never approved here, or the password manager's tool
    /// isn't where it was.
    NotSetUp,
    /// Its settings were edited after they were approved.
    Changed,
    /// Its settings are damaged or from a newer version.
    Unreadable,
}

/// The logins one application may use on this computer.
pub struct Saved {
    app: App,
    storage: Storage,
    entries: Arc<dyn Entries>,
}

/// What this computer's credential store remembers about an approved login.
///
/// It is one entry, so typed values are replaced together with the settings
/// they belong to.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    /// [`Login::fingerprint`] of the approved settings.
    settings: String,
    /// The password manager's tool on this computer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    username: Option<Zeroizing<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    password: Option<Zeroizing<String>>,
}

impl Approval {
    /// Approve exactly these settings.
    ///
    /// # Errors
    /// Returns [`Error::Source`] when one credential store entry can't hold it.
    pub(crate) fn new(login: &Login, supply: Supply) -> Result<Self> {
        let (program, username, password) = match supply {
            Supply::Typed { username, password } => (None, username, Some(password)),
            Supply::Program(program) => (Some(program), None, None),
        };
        let approval = Self {
            settings: login.fingerprint(),
            program,
            username,
            password,
        };
        if approval.encode().len() > ENTRY_BYTES {
            return Err(Error::Source(format!(
                "the username and password, or the path of the password manager's tool, are too \
                 long for {STORE}"
            )));
        }
        Ok(approval)
    }

    /// The same approval for settings that only name other text to look for
    /// after signing in.
    pub(crate) fn for_settings(self, login: &Login) -> Self {
        Self {
            settings: login.fingerprint(),
            ..self
        }
    }

    pub(crate) fn program(&self) -> Option<&str> {
        self.program.as_deref()
    }

    fn encode(&self) -> Zeroizing<String> {
        Zeroizing::new(serde_json::to_string(self).expect("plain text always serializes"))
    }

    /// A typed value, if it was typed for these settings.
    fn typed(self, settings: &str, part: &str) -> Option<Zeroizing<String>> {
        match part {
            _ if self.settings != settings => None,
            "username" => self.username,
            "password" => self.password,
            _ => None,
        }
    }
}

/// What supplies a login's values on this computer.
pub(crate) enum Supply {
    /// Typed by the person, on its way to the credential store.
    Typed {
        username: Option<Zeroizing<String>>,
        password: Zeroizing<String>,
    },
    /// Read each time by the password manager's tool at this path.
    Program(String),
}

/// The credential store entry that holds a login's [`Approval`].
fn approval_entry(name: &str) -> String {
    format!("login.{name}.approval")
}

/// Names a typed value together with the settings it was typed for. [`Reader`]
/// refuses it once other settings are approved.
pub(crate) fn typed_entry(name: &str, settings: &str, part: &str) -> String {
    format!("login.{name}.{settings}.{part}")
}

impl Saved {
    /// The signed-in user's logins.
    ///
    /// # Errors
    /// Returns [`Error::Storage`] when the user has no folder for settings.
    pub fn for_user(app: App) -> Result<Self> {
        Ok(Self::new(
            app,
            Storage::for_user(app.name)?,
            store::entries(app.service),
        ))
    }

    /// Keep logins in the given places, for tests and portable installations.
    #[must_use]
    pub fn new(app: App, storage: Storage, entries: Arc<dyn Entries>) -> Self {
        Self {
            app,
            storage,
            entries,
        }
    }

    /// An approved login and the readers for its parts. Bind them to
    /// [`Login::origin`] and to no other site. Typed values can be read only
    /// while these settings stay approved.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`], [`Error::NotSetUp`], [`Error::Changed`] or
    /// [`Error::Unreadable`] for a login that can't be used, and the errors of
    /// the settings folder and the credential store.
    pub fn ready(&self, name: &str) -> Result<(Login, Credential)> {
        let login = self.login(name)?.ok_or_else(|| Error::NotFound {
            name: name.to_owned(),
            command: self.add_command(name),
        })?;
        let program = self.program(name, &login)?;
        let credential = login.credential(name, program.as_deref())?;
        Ok((login, credential))
    }

    /// Reads values for a broker: this application's entries and the user's own
    /// password manager profiles.
    #[must_use]
    pub fn host(&self) -> Arc<dyn providers::Host> {
        self.host_with(None, None)
    }

    /// [`Self::host`] with a Bitwarden session key and an approval that aren't
    /// saved yet.
    pub(crate) fn host_with(
        &self,
        session: Option<Zeroizing<String>>,
        approval: Option<Approval>,
    ) -> Arc<dyn providers::Host> {
        Arc::new(Reader {
            entries: Arc::clone(&self.entries),
            session,
            approval,
        })
    }

    /// The application's name, as a person types it.
    pub(crate) fn app_name(&self) -> &'static str {
        self.app.name
    }

    /// The command that sets up or approves `name`.
    pub(crate) fn add_command(&self, name: &str) -> String {
        format!("{} credential add {name}", self.app.name)
    }

    /// Refuse a name that no login can have. Storage reserves some names too.
    pub(crate) fn check_name(&self, name: &str) -> Result<()> {
        match self.login(name) {
            Err(
                error @ (Error::InvalidName(_) | Error::Storage(storage::Error::InvalidName(_))),
            ) => Err(error),
            _ => Ok(()),
        }
    }

    /// Refuse while the settings folder can't be reached, before a person goes
    /// through a sign-in that couldn't be saved.
    pub(crate) fn check_reachable(&self) -> Result<()> {
        match self.storage.settings().location()? {
            storage::Location::Offline(folder) => {
                Err(Error::Storage(storage::Error::Unavailable(folder)))
            }
            _ => Ok(()),
        }
    }

    /// The saved settings, approved or not.
    pub(crate) fn login(&self, name: &str) -> Result<Option<Login>> {
        let contents = match self.storage.settings().read(&file(name)?) {
            Err(storage::Error::TooLarge(_)) => return Err(Error::Unreadable(name.to_owned())),
            contents => contents?,
        };
        contents
            .map(|contents| Login::decode(name, &contents))
            .transpose()
    }

    pub(crate) fn state(&self, name: &str, login: &Login) -> Result<State> {
        match self.approval(name, login) {
            Ok(_) => Ok(State::Ready),
            Err(Error::NotSetUp { .. }) => Ok(State::NotSetUp),
            Err(Error::Changed { .. }) => Ok(State::Changed),
            Err(error) => Err(error),
        }
    }

    /// The approved path of the password manager's tool, if the login uses one.
    pub(crate) fn program(&self, name: &str, login: &Login) -> Result<Option<String>> {
        Ok(self.approval(name, login)?.program)
    }

    /// Names of saved logins after the position `after`, and the position to
    /// continue after. Both positions are file names of logins.
    pub(crate) fn names(
        &self,
        after: Option<&str>,
        limit: PageLimit,
    ) -> Result<(Vec<String>, Option<String>)> {
        let mut after = after.map(str::to_owned);
        loop {
            let page = self
                .storage
                .settings()
                .list(FOLDER, after.as_deref(), limit)?;
            let names: Vec<_> = page
                .names
                .iter()
                .filter_map(|file| file.strip_suffix(".json"))
                .filter(|name| is_name(name))
                .map(str::to_owned)
                .collect();
            if page.next.is_none() {
                return Ok((names, None));
            }
            if let Some(last) = names.last() {
                let next = format!("{last}.json");
                return Ok((names, Some(next)));
            }
            // This page held only files that aren't logins.
            after = page.next;
        }
    }

    /// Save settings a person just reviewed, with this computer's approval of
    /// them.
    pub(crate) fn save(
        &self,
        name: &str,
        login: &Login,
        approval: &Approval,
        session: Option<&str>,
    ) -> Result<()> {
        let file = file(name)?;
        let _lock = self.storage.lock(FOLDER, LOCK_WAIT)?;
        // If saving stops before the approval, the old one doesn't match the
        // new settings, so the login is refused.
        self.storage.settings().write(&file, &login.encode())?;
        self.entries
            .set(&approval_entry(name), &approval.encode())?;
        // Saved only once an approved login uses it.
        if let Some(key) = session {
            self.entries.set(BITWARDEN_SESSION, key)?;
        }
        self.forget_unused_session()
    }

    /// Forget a login and everything typed for it. Returns whether it existed.
    pub(crate) fn remove(&self, name: &str) -> Result<bool> {
        let file = file(name)?;
        let _lock = self.storage.lock(FOLDER, LOCK_WAIT)?;
        // First, because it fails while the settings folder can't be reached.
        // What was typed for the login then stays usable.
        let existed = self.storage.settings().remove(&file)?;
        let approval = approval_entry(name);
        let approved = self.entries.contains(&approval)?;
        self.entries.remove(&approval)?;
        self.forget_unused_session()?;
        Ok(existed || approved)
    }

    /// Save a new Bitwarden session key for a login that is still approved.
    pub(crate) fn renew_session(&self, name: &str, login: &Login, key: &str) -> Result<()> {
        let _lock = self.storage.lock(FOLDER, LOCK_WAIT)?;
        self.approval(name, login)?;
        Ok(self.entries.set(BITWARDEN_SESSION, key)?)
    }

    /// Remove the Bitwarden session key once no approved login uses it.
    fn forget_unused_session(&self) -> Result<()> {
        let mut after = None;
        loop {
            let (names, next) = self.names(after.as_deref(), PageLimit::MAX)?;
            for name in names {
                match self.login(&name) {
                    Ok(Some(login)) if matches!(login.source, Source::Bitwarden { .. }) => {
                        if self.state(&name, &login)? == State::Ready {
                            return Ok(());
                        }
                    }
                    // This login may use it.
                    Err(Error::Storage(storage::Error::Unavailable(_))) => return Ok(()),
                    Ok(_) | Err(Error::Unreadable(_) | Error::Storage(_)) => {}
                    Err(error) => return Err(error),
                }
            }
            if next.is_none() {
                return Ok(self.entries.remove(BITWARDEN_SESSION)?);
            }
            after = next;
        }
    }

    /// This computer's approval of exactly these settings.
    fn approval(&self, name: &str, login: &Login) -> Result<Approval> {
        let approval = read_approval(self.entries.as_ref(), name)?
            // A tool that moved has to be reviewed in its new place.
            .filter(|approval| {
                let program = approval.program.as_deref();
                program.is_none_or(|program| Path::new(program).is_file())
            })
            .ok_or_else(|| Error::NotSetUp {
                name: name.to_owned(),
                command: self.add_command(name),
            })?;
        if approval.settings != login.fingerprint() {
            return Err(Error::Changed {
                name: name.to_owned(),
                command: self.add_command(name),
            });
        }
        Ok(approval)
    }
}

/// An approval this version can't read approves nothing.
fn read_approval(
    entries: &dyn Entries,
    name: &str,
) -> std::result::Result<Option<Approval>, StoreError> {
    let saved = entries.get(&approval_entry(name))?;
    Ok(saved.and_then(|text| serde_json::from_str(&text).ok()))
}

/// The name of a login's file in the settings folder.
fn file(name: &str) -> Result<String> {
    if is_name(name) {
        Ok(format!("{FOLDER}/{name}.json"))
    } else {
        Err(Error::InvalidName(name.to_owned()))
    }
}

/// Whether `name` can name a login, in a workflow and in a file.
fn is_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

struct Reader {
    entries: Arc<dyn Entries>,
    /// Used in place of the saved Bitwarden session key.
    session: Option<Zeroizing<String>>,
    /// Used in place of the saved approvals.
    approval: Option<Approval>,
}

impl Reader {
    fn read(&self, entry: &str) -> std::result::Result<Option<Zeroizing<String>>, StoreError> {
        if entry == BITWARDEN_SESSION {
            return match &self.session {
                Some(key) => Ok(Some(key.clone())),
                None => self.entries.get(entry),
            };
        }
        // The parts of a `typed_entry`.
        let parts: Vec<_> = entry.split('.').collect();
        let ["login", name, settings, part] = parts[..] else {
            return Ok(None);
        };
        let approval = match &self.approval {
            Some(approval) => Some(approval.clone()),
            None => read_approval(self.entries.as_ref(), name)?,
        };
        Ok(approval.and_then(|approval| approval.typed(settings, part)))
    }
}

impl providers::Host for Reader {
    fn keychain(&self, entry: &str) -> providers::Result<Zeroizing<String>> {
        let failure = |code, message: &str| providers::Error {
            code,
            message: message.to_owned(),
        };
        self.read(entry)
            .map_err(|error| match error {
                StoreError::Locked => failure("secret_store_locked", "unlock the credential store"),
                _ => failure(
                    "secret_provider_unavailable",
                    "the credential store is unavailable",
                ),
            })?
            .ok_or_else(|| failure("secret_sign_in_required", "the entry is missing"))
    }

    fn home(&self, _: &str) -> Option<PathBuf> {
        std::env::home_dir()
    }
}
