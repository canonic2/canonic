//! The `credential` command that every application offers in the same form.

mod add;
mod ask;
mod reply;
#[cfg(test)]
mod tests;

pub use reply::{Failure, Outcome, Parts, Reply, Row};

use crate::{
    Browser, Error, Login, PRINCIPAL, Result, Saved,
    manager::{Manager, STORE, installed},
};
use ask::{Ask, Terminal};
use canonic_connection_kit_credentials::{
    self as credentials, Broker, Credential, Delivery, Grant, Use,
};
use canonic_connection_kit_providers::Host;
use canonic_storage_kit::PageLimit;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// How long a password manager may take, including a person's approval.
const WAIT: Duration = Duration::from_secs(90);
/// The most logins one command may name.
const MAX_NAMES: usize = 64;

/// Save website logins under short names, without showing a password.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Save a login, or approve one that came from another computer.
    Add {
        /// Short name to use for the login, such as `bank`.
        name: String,
        /// Address of the sign-in page. Asked for when left out.
        #[arg(long, value_name = "ADDRESS")]
        site: Option<String>,
    },
    /// List saved logins and whether they can be used on this computer.
    List {
        /// Continue a list with the cursor from its last page.
        #[arg(long)]
        cursor: Option<String>,
        /// Logins on each page, 1 to 100. The default is 50.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Check that logins can be read. Shows which parts they have, not their values.
    Test {
        /// Names of the logins.
        #[arg(required = true, value_name = "NAME")]
        names: Vec<String>,
    },
    /// Forget logins and anything typed for them.
    Remove {
        /// Names of the logins.
        #[arg(required = true, value_name = "NAME")]
        names: Vec<String>,
        /// Remove them without asking.
        #[arg(long)]
        yes: bool,
    },
}

/// Run one command. `browser` tries out a login before it is saved. `terminal`
/// says whether a person can answer questions on this process's terminal.
///
/// A command that names several logins returns [`Reply::Several`], where some
/// may have failed.
///
/// # Errors
/// Returns [`Error::NeedsTerminal`] when a person has to answer and none can,
/// [`Error::Cancelled`] when they stop, and the failures of the password
/// manager, the sign-in page, the settings folder and the credential store.
pub fn run(
    command: Command,
    saved: &Saved,
    browser: &dyn Browser,
    terminal: bool,
) -> Result<Reply> {
    let mut ask = Terminal;
    let ask = terminal.then_some(&mut ask as &mut dyn Ask);
    answer(command, saved, browser, ask)
}

fn answer(
    command: Command,
    saved: &Saved,
    browser: &dyn Browser,
    ask: Option<&mut dyn Ask>,
) -> Result<Reply> {
    match command {
        Command::Add { name, site } => {
            // Checked first, because the name becomes part of a command to run.
            saved.check_name(&name)?;
            // Only a person can approve where a password is sent.
            let ask = ask.ok_or_else(|| Error::NeedsTerminal(saved.add_command(&name)))?;
            saved.check_reachable()?;
            let tools = installed(std::env::var_os("PATH").as_deref());
            add::run(ask, saved, browser, &tools, &name, site.as_deref())
        }
        Command::List { cursor, limit } => {
            let limit = limit.map_or_else(|| Ok(PageLimit::default()), PageLimit::new)?;
            let (names, next) = saved.names(cursor.as_deref(), limit)?;
            let logins = names
                .iter()
                .filter_map(|name| Row::read(saved, name).transpose())
                .collect::<Result<_>>()?;
            Ok(Reply::Page { logins, next })
        }
        Command::Test { names } => {
            check_names(saved, &names)?;
            each(names, |name| {
                let (login, credential) = saved.ready(name)?;
                let parts = read(saved.host(), name, &login, credential)?;
                let name = name.to_owned();
                Ok(Reply::Tested { name, parts })
            })
        }
        Command::Remove { names, yes } => {
            check_names(saved, &names)?;
            if !yes {
                let ask = ask.ok_or(Error::NeedsConfirmation)?;
                let mut review: Vec<_> = names
                    .iter()
                    .map(|name| format!("Remove the login `{name}`"))
                    .collect();
                review.push("Your password manager keeps its own copy.".to_owned());
                let question = if names.len() == 1 {
                    "Remove this login?"
                } else {
                    "Remove these logins?"
                };
                ask.confirm(&review.join("\n"), question, "Remove")?;
            }
            each(names, |name| {
                let existed = saved.remove(name)?;
                let name = name.to_owned();
                Ok(Reply::Removed { name, existed })
            })
        }
    }
}

/// Check every name before doing anything with the first one.
fn check_names(saved: &Saved, names: &[String]) -> Result<()> {
    if names.len() > MAX_NAMES {
        return Err(Error::InvalidNames);
    }
    for (index, name) in names.iter().enumerate() {
        saved.check_name(name)?;
        if names[..index].contains(name) {
            return Err(Error::InvalidNames);
        }
    }
    Ok(())
}

/// Run an operation for each login. A failure doesn't stop the others.
fn each(names: Vec<String>, mut run: impl FnMut(&str) -> Result<Reply>) -> Result<Reply> {
    if let [name] = names.as_slice() {
        return run(name);
    }
    let results = names
        .into_iter()
        .map(|item| {
            let result = run(&item);
            Outcome::new(item, result)
        })
        .collect();
    Ok(Reply::several(results))
}

/// Read a login the way a sign-in would, and report only which parts it has.
fn read(host: Arc<dyn Host>, name: &str, login: &Login, credential: Credential) -> Result<Parts> {
    let end = Instant::now() + WAIT;
    lend(host, name, login, credential, end, |grant| {
        let purpose = grant.purpose().clone();
        grant
            .dispatch(PRINCIPAL, &purpose, end, |delivery| match delivery {
                Delivery::Login { username, otp, .. } => Parts {
                    username: username.is_some(),
                    code: otp.is_some(),
                },
                Delivery::Value(_) | Delivery::Mediated(_) => Parts::default(),
            })
            .map_err(|error| failure(login.source.manager(), &error))
    })
}

/// Let `consume` use a login on its own site until `end`.
fn lend<T>(
    host: Arc<dyn Host>,
    name: &str,
    login: &Login,
    credential: Credential,
    end: Instant,
    consume: impl FnOnce(Grant) -> Result<T>,
) -> Result<T> {
    let origin = login.origin();
    let mut broker = Broker::new(host);
    let grant = broker
        .bind(name, credential, Use::SignIn { origin })
        .and_then(|()| broker.delegate(name, PRINCIPAL, end))
        .map_err(|error| failure(login.source.manager(), &error))?;
    consume(grant)
}

fn failure(manager: Option<Manager>, error: &credentials::Error) -> Error {
    match (manager, error) {
        (Some(manager), credentials::Error::Provider(code)) => manager.failure(code),
        (Some(manager), credentials::Error::Expired) => manager.failure("secret_provider_timeout"),
        (None, credentials::Error::Provider("secret_store_locked")) => {
            Error::Source(format!("unlock {STORE} and try again"))
        }
        (None, credentials::Error::Provider("secret_sign_in_required")) => {
            Error::Source(format!("{STORE} has no password for this login"))
        }
        (None, credentials::Error::Provider(_)) => Error::Source(format!("{STORE} is unavailable")),
        (_, error) => Error::Source(error.to_string()),
    }
}
