//! Guides a person from a name to a login that this computer may use.

use super::{Ask, Parts, Reply, Row, WAIT, read};
use crate::{
    Error, Login, Result, Saved, State,
    login::{BITWARDEN_SESSION, Source, address},
    manager::{Manager, STORE, Tool},
    saved::Supply,
};
use canonic_connection_kit_providers::{
    self as providers, Host,
    search::{Account, Bitwarden, Item, Match, OnePassword, Query, same_site, saved_host},
};
use canonic_tui_kit::picker::Choice;
use std::{path::Path, sync::Arc, time::Instant};
use url::Url;
use zeroize::Zeroizing;

/// Settings the person still has to approve.
struct Draft {
    login: Login,
    supply: Supply,
    /// What the password manager says about the item, when it can tell.
    item: Option<Item>,
}

struct Setup<'a> {
    ask: &'a mut dyn Ask,
    saved: &'a Saved,
    tools: &'a [Tool],
    /// A new Bitwarden session key. It is saved only once the person has
    /// accepted the login.
    session: Option<Zeroizing<String>>,
}

pub(super) fn run(
    ask: &mut dyn Ask,
    saved: &Saved,
    tools: &[Tool],
    name: &str,
    site: Option<&str>,
) -> Result<Reply> {
    let found = saved.login(name);
    let replaces = !matches!(found, Ok(None));
    let existing = match found {
        Err(Error::Unreadable(_)) => None,
        found => found?,
    };
    let mut setup = Setup {
        ask,
        saved,
        tools,
        session: None,
    };
    // An address on the command line asks for a new login.
    let draft = match existing.filter(|_| site.is_none()) {
        None => setup.create(site)?,
        Some(login) => {
            let state = saved.state(name, &login)?;
            if setup.start_over(name, &login, state)? {
                setup.create(None)?
            } else if state == State::Ready {
                if let Source::Bitwarden { .. } = login.source {
                    setup.renew(name, &login)?;
                }
                return Ok(Reply::Saved(Row::new(name, &login, state)));
            } else {
                setup.approve(login)?
            }
        }
    };
    let parts = match &draft.supply {
        Supply::Typed { username, .. } => Parts {
            username: username.is_some(),
            code: false,
        },
        Supply::Program(program) => {
            let credential = draft.login.credential(name, Some(program))?;
            read(setup.host(), name, &draft.login, credential)?
        }
    };
    let warning = draft.warning();
    let review = draft.review(name, replaces, parts, warning.as_deref());
    if warning.is_some() {
        let question = format!("Use this login on {} anyway?", draft.login.origin());
        setup.ask.confirm(&review, &question, "Use it anyway")?;
    } else {
        setup.ask.confirm(&review, "Save this login?", "Save")?;
    }
    let session = setup.session.as_deref().map(String::as_str);
    saved.save(name, &draft.login, draft.supply, session)?;
    Ok(Reply::Saved(Row::new(name, &draft.login, State::Ready)))
}

impl Setup<'_> {
    fn host(&self) -> Arc<dyn Host> {
        self.saved.host_with(self.session.clone())
    }

    /// Ask for a new Bitwarden session key if the one a login uses has ended.
    fn renew(&mut self, name: &str, login: &Login) -> Result<()> {
        // The key goes only to the tool the person approved.
        if let Some(program) = self.saved.program(name, login)? {
            self.unlock(&Tool {
                manager: Manager::Bitwarden,
                program,
            })?;
        }
        if let Some(key) = &self.session {
            self.saved.renew_session(name, login, key)?;
        }
        Ok(())
    }

    /// Ask whether to replace a login that already has settings, or go on
    /// with them.
    fn start_over(&mut self, name: &str, login: &Login, state: State) -> Result<bool> {
        let go_on = if state == State::Ready {
            "Keep it as it is"
        } else {
            "Review it for this computer"
        };
        let chosen = self.ask.choose(
            &format!("`{name}` is already saved"),
            &format!("{} with {}", login.origin(), login.source.keeper()),
            vec![
                Choice::new("go-on", go_on),
                Choice::new("replace", "Set it up again"),
            ],
        )?;
        Ok(chosen == "replace")
    }

    /// Prepare saved settings for use on this computer.
    fn approve(&mut self, login: Login) -> Result<Draft> {
        let Some(manager) = login.source.manager() else {
            let username = if let Source::Typed { username: true } = login.source {
                // The settings say that the site asks for one.
                let text = self.ask.text("Username")?;
                if text.is_empty() {
                    return Err(Error::Source("no username was typed".into()));
                }
                Some(Zeroizing::new(text))
            } else {
                None
            };
            return Ok(Draft {
                login,
                supply: self.typed(username)?,
                item: None,
            });
        };
        let tool = self.tool(manager)?;
        // The manager says which field is which. Edited settings could pass off
        // the password as the username.
        let (source, item) = match &login.source {
            Source::OnePassword {
                account,
                vault,
                item,
                ..
            } => self.one_password_item(&tool, account, vault, item)?,
            Source::Bitwarden { item, .. } => {
                // The tool gets the session key before the final review.
                let review = format!("Read with: {}", one_line(&tool.program));
                let question = "Let this tool use your Bitwarden session?";
                self.ask.confirm(&review, question, "Allow")?;
                self.unlock(&tool)?;
                self.bitwarden_item(&tool, item)?
            }
            source => (source.clone(), None),
        };
        Ok(Draft {
            login: Login::new(login.page(), source)?,
            supply: Supply::Program(tool.program),
            item,
        })
    }

    fn one_password_item(
        &self,
        tool: &Tool,
        account: &str,
        vault: &str,
        id: &str,
    ) -> Result<(Source, Option<Item>)> {
        let item = one_password(self.host().as_ref(), tool)
            .item(account, vault, id, deadline())
            .map_err(failed(tool.manager))?;
        let source = Source::OnePassword {
            account: account.to_owned(),
            vault: vault.to_owned(),
            item: id.to_owned(),
            username: item.username.clone(),
            password: item.password.clone(),
            code: item.code.clone(),
        };
        Ok((source, Some(item)))
    }

    fn bitwarden_item(&self, tool: &Tool, id: &str) -> Result<(Source, Option<Item>)> {
        let item = bitwarden(self.host().as_ref(), tool)
            .item(id, deadline())
            .map_err(failed(tool.manager))?;
        let source = Source::Bitwarden {
            item: id.to_owned(),
            username: item.username.is_some(),
        };
        Ok((source, Some(item)))
    }

    fn create(&mut self, site: Option<&str>) -> Result<Draft> {
        let page = match site {
            Some(site) => address(site)?,
            None => address(&self.ask.text("Address of the sign-in page")?)?,
        };
        let choices = self
            .tools
            .iter()
            .enumerate()
            .map(|(index, tool)| {
                let mut choice = Choice::new(index.to_string(), tool.manager.label());
                choice.detail.clone_from(&tool.program);
                choice
            })
            .chain([Choice::new("type", format!("Type it now, kept in {STORE}"))])
            .collect();
        let chosen = self.ask.choose(
            "Where is the password?",
            "Password managers found on this computer are listed.",
            choices,
        )?;
        let Some(tool) = at(self.tools, &chosen).cloned() else {
            let text = self
                .ask
                .text("Username, or nothing if the site asks only for a password")?;
            let username = Some(Zeroizing::new(text)).filter(|text| !text.is_empty());
            let source = Source::Typed {
                username: username.is_some(),
            };
            return Ok(Draft {
                login: Login::new(page.as_str(), source)?,
                supply: self.typed(username)?,
                item: None,
            });
        };
        let (source, item) = self.source(&tool, &page)?;
        Ok(Draft {
            login: Login::new(page.as_str(), source)?,
            supply: Supply::Program(tool.program),
            item,
        })
    }

    /// Ask for the password that goes with `username`.
    fn typed(&mut self, username: Option<Zeroizing<String>>) -> Result<Supply> {
        let password = self.ask.secret("Password")?;
        if password.is_empty() {
            return Err(Error::Source("no password was typed".into()));
        }
        Ok(Supply::Typed { username, password })
    }

    /// Pick an item in a password manager.
    fn source(&mut self, tool: &Tool, page: &Url) -> Result<(Source, Option<Item>)> {
        let site = page.host_str().unwrap_or_default();
        Ok(match tool.manager {
            Manager::OnePassword => {
                let host = self.host();
                let manager = one_password(host.as_ref(), tool);
                let accounts = manager.accounts(deadline()).map_err(failed(tool.manager))?;
                let account = self.account(accounts)?;
                let found = self.pick(tool.manager, site, |query| {
                    manager.find(&account, query, deadline())
                })?;
                self.one_password_item(tool, &account, &found.vault, &found.id)?
            }
            Manager::Bitwarden => {
                self.unlock(tool)?;
                let host = self.host();
                let manager = bitwarden(host.as_ref(), tool);
                let found =
                    self.pick(tool.manager, site, |query| manager.find(query, deadline()))?;
                self.bitwarden_item(tool, &found.id)?
            }
            Manager::LastPass => (
                Source::LastPass {
                    item: self.id("LastPass item ID")?,
                },
                None,
            ),
            Manager::Dashlane => (
                Source::Dashlane {
                    item: self.id("Dashlane item ID")?,
                },
                None,
            ),
            Manager::ProtonPass => (
                Source::ProtonPass {
                    share: self.id("Proton Pass share ID of the vault")?,
                    item: self.id("Proton Pass item ID")?,
                },
                None,
            ),
            Manager::NordPass => (
                Source::NordPass {
                    item: self.id("NordPass item ID")?,
                },
                None,
            ),
        })
    }

    fn id(&mut self, title: &str) -> Result<String> {
        Ok(self.ask.text(title)?.trim().to_owned())
    }

    /// Choose between several signed-in accounts.
    fn account(&mut self, mut accounts: Vec<Account>) -> Result<String> {
        if accounts.len() > 1 {
            let choices = accounts
                .iter()
                .map(|account| Choice::new(&account.id, &account.name))
                .collect();
            return self.ask.choose("Which 1Password account?", "", choices);
        }
        accounts
            .pop()
            .map(|account| account.id)
            .ok_or_else(|| Manager::OnePassword.failure("secret_sign_in_required"))
    }

    /// Choose a login saved for `site`, or search for another one.
    fn pick(
        &mut self,
        manager: Manager,
        site: &str,
        find: impl Fn(Query<'_>) -> providers::Result<Vec<Match>>,
    ) -> Result<Match> {
        let label = manager.label();
        let mut found = find(Query::Host(site)).map_err(failed(manager))?;
        let mut context = format!("Logins saved for {site} in {label}.");
        loop {
            if found.is_empty() {
                self.ask.say(&format!("No matching login in {label}."))?;
            } else {
                let choices = found
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        let mut choice = Choice::new(index.to_string(), &item.title);
                        choice.detail = item.username.clone().unwrap_or_default();
                        choice
                    })
                    .chain([Choice::new("search", "Search for another login")])
                    .collect();
                let chosen = self.ask.choose("Which login?", &context, choices)?;
                if let Some(item) = at(&found, &chosen) {
                    return Ok(item.clone());
                }
            }
            let text = self
                .ask
                .text("Search titles, usernames and addresses, or nothing for every login")?;
            found = find(Query::Text(&text)).map_err(failed(manager))?;
            context = format!("Logins found in {label}.");
        }
    }

    /// Make sure the saved Bitwarden session key works, or ask for a new one.
    fn unlock(&mut self, tool: &Tool) -> Result<()> {
        match self.unlocked(tool) {
            Ok(()) => return Ok(()),
            // Neither says that the saved key has ended.
            Err(error)
                if matches!(
                    error.code,
                    "secret_provider_timeout" | "secret_store_locked"
                ) =>
            {
                return Err(tool.manager.failure(error.code));
            }
            Err(_) => {}
        }
        let key = self
            .ask
            .secret("Bitwarden session key, from `bw unlock --raw` in another terminal")?;
        self.session = Some(Zeroizing::new(key.trim().to_owned()));
        self.unlocked(tool).map_err(failed(tool.manager))
    }

    fn unlocked(&self, tool: &Tool) -> providers::Result<()> {
        bitwarden(self.host().as_ref(), tool).unlocked(deadline())
    }

    fn tool(&self, manager: Manager) -> Result<Tool> {
        self.tools
            .iter()
            .find(|tool| tool.manager == manager)
            .cloned()
            .ok_or_else(|| {
                Error::Source(format!(
                    "install {}'s `{}` tool on this computer first",
                    manager.label(),
                    manager.program()
                ))
            })
    }
}

impl Draft {
    /// What the person approves: where the login is used and who supplies it.
    fn review(&self, name: &str, replaces: bool, parts: Parts, warning: Option<&str>) -> String {
        let action = if replaces { "Replace" } else { "Save" };
        let source = &self.login.source;
        let from = match (&self.item, source.item()) {
            (Some(item), _) => format!("{}, {}", source.keeper(), one_line(&item.title)),
            (None, Some(id)) => format!("{}, item {}", source.keeper(), one_line(id)),
            (None, None) => source.keeper().to_owned(),
        };
        let mut lines = vec![
            format!("{action} the login `{name}`"),
            format!("Used only on: {}", self.login.origin()),
            format!("Sign-in page: {}", self.login.page()),
            format!("Password from: {from}"),
        ];
        if let Supply::Program(program) = &self.supply {
            lines.push(format!("Read with: {}", one_line(program)));
        }
        lines.push(format!("Found: {}", parts.describe()));
        lines.extend(warning.map(str::to_owned));
        lines.join("\n")
    }

    /// Says so when the password manager saved this item for another site, or
    /// can't say which site it is for.
    fn warning(&self) -> Option<String> {
        if let Supply::Typed { .. } = self.supply {
            return None;
        }
        let keeper = self.login.source.keeper();
        let Some(item) = &self.item else {
            return Some(format!(
                "Warning: {keeper} can't say which site this item is for. Check its ID."
            ));
        };
        let page = Url::parse(self.login.page()).ok()?;
        let host = page.host_str()?;
        if item.sites.iter().any(|site| same_site(host, site)) {
            return None;
        }
        Some(match item.sites.iter().find_map(|site| saved_host(site)) {
            Some(site) => format!("Warning: {keeper} saved this item for {site}, not {host}."),
            None => format!("Warning: {keeper} has no website saved for this item."),
        })
    }
}

/// Names come from a password manager and must not add lines to a review.
fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
}

/// The entry a picker returned by its position, if it returned one.
fn at<'a, T>(entries: &'a [T], chosen: &str) -> Option<&'a T> {
    entries.get(chosen.parse::<usize>().ok()?)
}

fn one_password<'a>(host: &'a dyn Host, tool: &'a Tool) -> OnePassword<'a> {
    OnePassword {
        host,
        executable: Path::new(&tool.program),
    }
}

fn bitwarden<'a>(host: &'a dyn Host, tool: &'a Tool) -> Bitwarden<'a> {
    Bitwarden {
        host,
        executable: Path::new(&tool.program),
        session_entry: BITWARDEN_SESSION,
    }
}

fn deadline() -> Instant {
    Instant::now() + WAIT
}

fn failed(manager: Manager) -> impl Fn(providers::Error) -> Error {
    move |error| manager.failure(error.code)
}
