//! Guides a person from a name to a login that this computer may use.

use super::{Ask, Parts, Reply, Row, WAIT, lend, read};
use crate::{
    Browser, Error, Login, Result, Saved, SignInPage, State,
    login::{BITWARDEN_SESSION, Source, address, signed_in},
    manager::{Manager, STORE, Tool},
    saved::{Approval, Supply},
};
use canonic_connection_kit_providers::{
    self as providers, Host,
    search::{Account, Bitwarden, Item, Match, OnePassword, Query, same_site, saved_host},
};
use canonic_tui_kit::picker::Choice;
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use url::Url;
use zeroize::Zeroizing;

/// How long one sign-in may take, including the password manager.
const SIGN_IN_WAIT: Duration = Duration::from_secs(180);

/// Settings the person still has to approve and that still have to work.
struct Draft {
    login: Login,
    approval: Approval,
    /// What the password manager says about the item, when it can tell.
    item: Option<Item>,
    page: SignInPage,
}

struct Setup<'a> {
    ask: &'a mut dyn Ask,
    saved: &'a Saved,
    browser: &'a dyn Browser,
    tools: &'a [Tool],
    /// A new Bitwarden session key. It is saved only once the person has
    /// accepted the login.
    session: Option<Zeroizing<String>>,
}

pub(super) fn run(
    ask: &mut dyn Ask,
    saved: &Saved,
    browser: &dyn Browser,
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
        browser,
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
                setup.approve(&login)?
            }
        }
    };
    let credential = draft.login.credential(name, draft.approval.program())?;
    let host = setup.trial_host(&draft.approval);
    let parts = read(host, name, &draft.login, credential)?;
    if draft.login.form().username.is_some() && !parts.username {
        let keeper = draft.login.source.keeper();
        return Err(Error::Source(format!(
            "the sign-in page asks for a username, and {keeper} has none for this login"
        )));
    }
    // The password goes to the site only after this answer.
    let warning = draft.warning();
    let app = saved.app_name();
    let review = draft.review(name, replaces, parts, app, warning.as_deref());
    if warning.is_some() {
        let question = format!("Use this login on {} anyway?", draft.login.origin());
        setup.ask.confirm(&review, &question, "Use it anyway")?;
    } else {
        let question = "Sign in now and save this login?";
        setup.ask.confirm(&review, question, "Sign in and save")?;
    }
    let draft = setup.sign_in(name, draft)?;
    let session = setup.session.as_deref().map(String::as_str);
    saved.save(name, &draft.login, &draft.approval, session)?;
    Ok(Reply::Saved(Row::new(name, &draft.login, State::Ready)))
}

impl Setup<'_> {
    fn host(&self) -> Arc<dyn Host> {
        self.saved.host_with(self.session.clone(), None)
    }

    /// Reads a login as if `approval` were saved already.
    fn trial_host(&self, approval: &Approval) -> Arc<dyn Host> {
        let approval = Some(approval.clone());
        self.saved.host_with(self.session.clone(), approval)
    }

    /// Show the sign-in page to the person and find its form.
    fn open(&mut self, address: &Url) -> Result<SignInPage> {
        self.ask.say("Opening the sign-in page…")?;
        let page = self.browser.open(address.as_str())?;
        if page.form.is_valid() {
            Ok(page)
        } else {
            let message = "the form on the sign-in page can't be used";
            Err(Error::SignIn(message.into()))
        }
    }

    /// Ask for text that tells the site from its sign-in page, unless `text`
    /// does.
    fn signed_in_text(&mut self, page: &SignInPage, text: Option<&str>) -> Result<String> {
        let mut text = text.map(str::to_owned);
        loop {
            let typed = match text.take() {
                Some(text) => text,
                None => self
                    .ask
                    .text("Text the site shows only after you sign in, such as `Sign out`")?,
            };
            match signed_in(&typed) {
                None => self.ask.say("Type a few words that the site shows.")?,
                Some(text) if page.shows(text) => self.ask.say(&format!(
                    "The sign-in page shows `{text}` too. Use text that appears after signing in."
                ))?,
                Some(text) => return Ok(text.to_owned()),
            }
        }
    }

    /// Sign in once in the open window, and settle how to recognize that it
    /// worked.
    fn sign_in(&mut self, name: &str, mut draft: Draft) -> Result<Draft> {
        self.ask.say("Signing in…")?;
        let credential = draft.login.credential(name, draft.approval.program())?;
        let end = Instant::now() + SIGN_IN_WAIT;
        let host = self.trial_host(&draft.approval);
        let window = &mut draft.page.window;
        let login = &draft.login;
        let mut recognized = lend(host, name, login, credential, end, |grant| {
            window.sign_in(login, grant)
        })?;
        while !recognized {
            self.ask.say(&format!(
                "The site doesn't show `{}`. Look at the browser window. If you are signed in, \
                 type other text it shows. If you aren't, cancel.",
                draft.login.signed_in()
            ))?;
            let text = self.signed_in_text(&draft.page, None)?;
            draft.login = draft.login.recognized_by(&text);
            recognized = draft.page.window.shows(&draft.login)?;
        }
        draft.approval = draft.approval.for_settings(&draft.login);
        Ok(draft)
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

    /// Prepare saved settings for use on this computer. The form is found again,
    /// because edited settings could name other fields.
    fn approve(&mut self, login: &Login) -> Result<Draft> {
        let address = address(login.page())?;
        let page = self.open(&address)?;
        let (source, supply, item) = match login.source.manager() {
            None => self.typed(&page)?,
            Some(manager) => self.reviewed(manager, &login.source)?,
        };
        let signed_in = self.signed_in_text(&page, Some(login.signed_in()))?;
        Draft::new(&address, page, &signed_in, source, supply, item)
    }

    /// Find the item that saved settings name.
    fn reviewed(
        &mut self,
        manager: Manager,
        source: &Source,
    ) -> Result<(Source, Supply, Option<Item>)> {
        let tool = self.tool(manager)?;
        // The manager says which field is which. Edited settings could pass off
        // the password as the username.
        let (source, item) = match source {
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
        Ok((source, Supply::Program(tool.program), item))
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
        let address = match site {
            Some(site) => address(site)?,
            None => address(&self.ask.text("Address of the sign-in page")?)?,
        };
        let page = self.open(&address)?;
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
        let (source, supply, item) = match at(self.tools, &chosen).cloned() {
            None => self.typed(&page)?,
            Some(tool) => {
                let (source, item) = self.source(&tool, &address)?;
                (source, Supply::Program(tool.program), item)
            }
        };
        let signed_in = self.signed_in_text(&page, None)?;
        Draft::new(&address, page, &signed_in, source, supply, item)
    }

    /// Ask for what the form on `page` needs.
    fn typed(&mut self, page: &SignInPage) -> Result<(Source, Supply, Option<Item>)> {
        let username = if page.form.username.is_some() {
            let text = Zeroizing::new(self.ask.text("Username")?);
            if text.is_empty() {
                return Err(Error::Source("no username was typed".into()));
            }
            Some(text)
        } else {
            None
        };
        let password = self.ask.secret("Password")?;
        if password.is_empty() {
            return Err(Error::Source("no password was typed".into()));
        }
        let source = Source::Typed {
            username: username.is_some(),
        };
        Ok((source, Supply::Typed { username, password }, None))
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
    fn new(
        address: &Url,
        page: SignInPage,
        signed_in: &str,
        source: Source,
        supply: Supply,
        item: Option<Item>,
    ) -> Result<Self> {
        let login = Login::new(address, page.form.clone(), signed_in, source);
        Ok(Self {
            approval: Approval::new(&login, supply)?,
            login,
            item,
            page,
        })
    }

    /// What the person approves: where the login is used, who supplies it and
    /// what may use it.
    fn review(
        &self,
        name: &str,
        replaces: bool,
        parts: Parts,
        app: &str,
        warning: Option<&str>,
    ) -> String {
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
        if let Some(program) = self.approval.program() {
            lines.push(format!("Read with: {}", one_line(program)));
        }
        lines.push(format!("Found: {}", parts.describe()));
        lines.push(format!(
            "Signed in when the site shows: {}",
            one_line(self.login.signed_in())
        ));
        lines.push(format!(
            "Used by: any workflow you run with {app}, including one an agent wrote"
        ));
        lines.extend(warning.map(str::to_owned));
        lines.join("\n")
    }

    /// Says so when the password manager saved this item for another site, or
    /// can't say which site it is for.
    fn warning(&self) -> Option<String> {
        // Typed values have no tool.
        self.approval.program()?;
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
