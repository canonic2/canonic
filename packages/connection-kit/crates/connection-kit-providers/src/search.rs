//! Looks through a password manager so a person can pick a login during setup.
//!
//! Some tools print passwords beside the names a search needs. Parsing skips
//! those values without copying them, and nothing here returns one.

use super::{Host, Result, cli, error, home, id, keychain};
use serde::{
    Deserialize,
    de::{DeserializeOwned, IgnoredAny},
};
use std::{path::Path, time::Instant};
use url::Url;
use zeroize::Zeroizing;

/// A list holds every login, so it may be much larger than one item.
const LIST_LIMIT: usize = 16 * 1024 * 1024;

/// What to look for.
#[derive(Clone, Copy, Debug)]
pub enum Query<'a> {
    /// Logins saved for this host, its parent domains or its subdomains.
    Host(&'a str),
    /// Logins whose title, username or address contains this text.
    Text(&'a str),
}

/// A signed-in account of a password manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    /// The account's email and address, for a person choosing between several.
    pub name: String,
}

/// A login that a search found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub id: String,
    /// The vault to read it from, or empty when the manager needs none.
    pub vault: String,
    pub title: String,
    pub username: Option<String>,
}

/// Which parts one login has and the addresses it was saved for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub title: String,
    pub sites: Vec<String>,
    /// The field that holds the username, when one is saved.
    pub username: Option<String>,
    /// The field that holds the password.
    pub password: String,
    /// The field that gives one-time codes, when one is set up.
    pub code: Option<String>,
}

/// 1Password through its `op` tool and desktop app.
pub struct OnePassword<'a> {
    pub host: &'a dyn Host,
    pub executable: &'a Path,
}

impl OnePassword<'_> {
    /// The accounts this tool can use.
    /// # Errors
    /// The tool failed, was not approved or missed the deadline.
    pub fn accounts(&self, deadline: Instant) -> Result<Vec<Account>> {
        #[derive(Deserialize)]
        struct Found {
            account_uuid: String,
            email: String,
            url: String,
        }
        let found: Vec<Found> = self.run(&["account", "list", "--format", "json"], deadline)?;
        Ok(found
            .into_iter()
            .map(|account| Account {
                name: format!("{} ({})", account.email, account.url),
                id: account.account_uuid,
            })
            .collect())
    }

    /// Logins in `account` that match, by title.
    /// # Errors
    /// The tool failed, was not approved or missed the deadline.
    pub fn find(&self, account: &str, query: Query<'_>, deadline: Instant) -> Result<Vec<Match>> {
        #[derive(Deserialize)]
        struct Found {
            id: String,
            title: String,
            vault: Vault,
            /// The username, for a login.
            additional_information: Option<String>,
            #[serde(default)]
            urls: Vec<Address>,
        }
        #[derive(Deserialize)]
        struct Vault {
            id: String,
        }
        let found: Vec<Found> = self.run(
            &[
                "item",
                "list",
                "--categories",
                "Login",
                "--account",
                id(account)?,
                "--format",
                "json",
            ],
            deadline,
        )?;
        Ok(by_title(
            found
                .into_iter()
                .filter(|item| {
                    let sites = item.urls.iter().map(|url| url.href.as_str());
                    query.matches(&item.title, item.additional_information.as_deref(), sites)
                })
                .map(|item| Match {
                    id: item.id,
                    vault: item.vault.id,
                    title: item.title,
                    username: item.additional_information.filter(|name| !name.is_empty()),
                })
                .collect(),
        ))
    }

    /// Which fields one login has.
    /// # Errors
    /// The tool failed, or the item has no single password field.
    pub fn item(&self, account: &str, vault: &str, item: &str, deadline: Instant) -> Result<Item> {
        #[derive(Deserialize)]
        struct Found {
            id: String,
            title: String,
            #[serde(default)]
            urls: Vec<Address>,
            #[serde(default)]
            fields: Vec<Field>,
        }
        #[derive(Deserialize)]
        struct Field {
            id: String,
            #[serde(default, rename = "type")]
            kind: String,
            #[serde(default)]
            purpose: String,
            value: Option<IgnoredAny>,
        }
        let found: Found = self.run(
            &[
                "item",
                "get",
                id(item)?,
                "--vault",
                id(vault)?,
                "--account",
                id(account)?,
                "--format",
                "json",
            ],
            deadline,
        )?;
        if found.id != item {
            return Err(error("secret_reference", "login ID did not match"));
        }
        let field = |wanted: fn(&Field) -> bool| {
            found
                .fields
                .iter()
                .find(|field| field.value.is_some() && wanted(field))
                .map(|field| field.id.clone())
        };
        Ok(Item {
            username: field(|field| field.purpose == "USERNAME"),
            password: field(|field| field.purpose == "PASSWORD").ok_or_else(no_password)?,
            code: field(|field| field.kind == "OTP"),
            title: found.title,
            sites: found.urls.into_iter().map(|url| url.href).collect(),
        })
    }

    fn run<T: DeserializeOwned>(&self, arguments: &[&str], deadline: Instant) -> Result<T> {
        parse(&cli::bounded(
            self.executable,
            arguments,
            Some(&home(self.host, "1password-cli")?),
            &[],
            LIST_LIMIT,
            deadline,
        )?)
    }
}

/// Bitwarden through its `bw` tool and a saved session key.
pub struct Bitwarden<'a> {
    pub host: &'a dyn Host,
    pub executable: &'a Path,
    /// Name of the credential store entry that holds the session key.
    pub session_entry: &'a str,
}

/// A Bitwarden item, which the tool prints with its password.
#[derive(Deserialize)]
struct BitwardenItem {
    id: String,
    name: String,
    login: Option<BitwardenLogin>,
}

#[derive(Deserialize)]
struct BitwardenLogin {
    username: Option<String>,
    password: Option<IgnoredAny>,
    uris: Option<Vec<BitwardenAddress>>,
}

#[derive(Deserialize)]
struct BitwardenAddress {
    uri: Option<String>,
}

impl Bitwarden<'_> {
    /// Check that the saved session key still unlocks the vault.
    /// # Errors
    /// There is no session key, or it has ended.
    pub fn unlocked(&self, deadline: Instant) -> Result<()> {
        self.reply(&["unlock", "--check", "--nointeraction"], deadline)
            .map(drop)
    }

    /// Logins that match, by title.
    /// # Errors
    /// The tool failed, the session ended or the deadline passed.
    pub fn find(&self, query: Query<'_>, deadline: Instant) -> Result<Vec<Match>> {
        let filter = match query {
            Query::Host(host) => format!("--url=https://{host}"),
            Query::Text(text) => format!("--search={text}"),
        };
        let found: Vec<BitwardenItem> =
            self.run(&["list", "items", &filter, "--nointeraction"], deadline)?;
        Ok(by_title(
            found
                .into_iter()
                .filter_map(|item| {
                    let login = item.login?;
                    Some(Match {
                        id: item.id,
                        vault: String::new(),
                        title: item.name,
                        username: login.username.filter(|name| !name.is_empty()),
                    })
                })
                .collect(),
        ))
    }

    /// Which fields one login has.
    /// # Errors
    /// The tool failed, the session ended or the item has no password.
    pub fn item(&self, item: &str, deadline: Instant) -> Result<Item> {
        let found: BitwardenItem =
            self.run(&["get", "item", id(item)?, "--nointeraction"], deadline)?;
        if found.id != item {
            return Err(error("secret_reference", "login ID did not match"));
        }
        let login = found.login.ok_or_else(no_password)?;
        login.password.ok_or_else(no_password)?;
        Ok(Item {
            title: found.name,
            sites: login
                .uris
                .into_iter()
                .flatten()
                .filter_map(|address| address.uri)
                .collect(),
            username: login
                .username
                .filter(|name| !name.is_empty())
                .map(|_| "username".to_owned()),
            password: "password".to_owned(),
            code: None,
        })
    }

    fn run<T: DeserializeOwned>(&self, arguments: &[&str], deadline: Instant) -> Result<T> {
        parse(&self.reply(arguments, deadline)?)
    }

    fn reply(&self, arguments: &[&str], deadline: Instant) -> Result<Zeroizing<Vec<u8>>> {
        let session = keychain::token(self.host, self.session_entry)?;
        cli::bounded(
            self.executable,
            arguments,
            Some(&home(self.host, "bitwarden")?),
            &[("BW_SESSION", &session)],
            LIST_LIMIT,
            deadline,
        )
    }
}

#[derive(Deserialize)]
struct Address {
    #[serde(default)]
    href: String,
}

impl Query<'_> {
    fn matches<'a>(
        self,
        title: &str,
        username: Option<&str>,
        mut sites: impl Iterator<Item = &'a str>,
    ) -> bool {
        match self {
            Self::Host(host) => sites.any(|site| same_site(host, site)),
            Self::Text(text) => {
                let text = text.to_lowercase();
                let contains = |value: &str| value.to_lowercase().contains(&text);
                contains(title) || username.is_some_and(contains) || sites.any(contains)
            }
        }
    }
}

/// The host of a saved address. The rest of the address may be private.
#[must_use]
pub fn saved_host(address: &str) -> Option<String> {
    Url::parse(address)
        .ok()
        .filter(Url::has_host)
        .or_else(|| Url::parse(&format!("https://{address}")).ok())?
        .host_str()
        .map(str::to_owned)
}

/// Whether a saved address belongs to `host`, one of its parent domains or one
/// of its subdomains. An address may leave out its scheme.
#[must_use]
pub fn same_site(host: &str, address: &str) -> bool {
    let Some(saved) = saved_host(address) else {
        return false;
    };
    let host = host.strip_prefix("www.").unwrap_or(host);
    let saved = saved.strip_prefix("www.").unwrap_or(&saved);
    let under = |child: &str, parent: &str| {
        parent.contains('.')
            && child
                .strip_suffix(parent)
                .is_some_and(|rest| rest.ends_with('.'))
    };
    host == saved || under(host, saved) || under(saved, host)
}

fn by_title(mut found: Vec<Match>) -> Vec<Match> {
    found.sort_by_cached_key(|item| (item.title.to_lowercase(), item.id.clone()));
    found
}

fn no_password() -> super::Error {
    error("secret_reference", "the item has no saved password")
}

/// Parse straight from the private buffer, so skipped values are never copied.
fn parse<T: DeserializeOwned>(reply: &Zeroizing<Vec<u8>>) -> Result<T> {
    let reply = if reply.trim_ascii().is_empty() {
        b"[]".as_slice()
    } else {
        reply.as_slice()
    };
    serde_json::from_slice(reply).map_err(|_| {
        error(
            "secret_provider_unavailable",
            "the password manager's reply was not understood",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_addresses_match_their_own_site_only() {
        for (host, address) in [
            ("bank.example", "https://bank.example/login"),
            ("www.bank.example", "bank.example"),
            ("login.bank.example", "https://bank.example"),
            ("bank.example", "https://login.bank.example:8443/x"),
            ("localhost", "http://localhost:3000"),
        ] {
            assert!(same_site(host, address), "{host} {address}");
        }
        for (host, address) in [
            ("bank.example", "https://notbank.example"),
            ("bank.example", "https://bank.example.attacker.test"),
            ("bank.example", "https://example"),
            ("bank.example", "https://other.example/bank.example"),
            ("bank.example", ""),
        ] {
            assert!(!same_site(host, address), "{host} {address}");
        }
    }

    #[cfg(unix)]
    mod tools {
        use super::*;
        use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

        struct Profile(PathBuf);
        impl Host for Profile {
            fn home(&self, _: &str) -> Option<PathBuf> {
                Some(self.0.clone())
            }
            fn keychain(&self, name: &str) -> Result<Zeroizing<String>> {
                assert_eq!(name, "session");
                Ok(Zeroizing::new("synthetic-session".to_owned()))
            }
        }

        fn tool(root: &Path, replies: &str) -> PathBuf {
            let path = root.join("tool");
            fs::write(
                &path,
                format!("#!/bin/sh\ncase \"$*\" in\n{replies}\n*) exit 4 ;;\nesac\n"),
            )
            .expect("write tool");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("executable");
            path
        }

        fn soon() -> Instant {
            Instant::now() + Duration::from_secs(5)
        }

        #[test]
        fn one_password_searches_and_names_fields_without_their_values() {
            let root = tempfile::tempdir().expect("fixture");
            let host = Profile(root.path().canonicalize().expect("absolute"));
            let executable = tool(
                &host.0,
                r#"'account list --format json')
echo '[{"account_uuid":"ACME","email":"ada@example.com","url":"acme.example.com"}]' ;;
'item list --categories Login --account ACME --format json')
echo '[{"id":"two","title":"Zebra","vault":{"id":"v"},"urls":[{"href":"https://zebra.example"}]},
{"id":"one","title":"Acme Bank","vault":{"id":"v"},"additional_information":"ada","urls":[{"href":"bank.example"}]}]' ;;
'item get one --vault v --account ACME --format json')
echo '{"id":"one","title":"Acme Bank","urls":[{"href":"bank.example"}],"fields":[
{"id":"username","type":"STRING","purpose":"USERNAME","value":"ada"},
{"id":"password","type":"CONCEALED","purpose":"PASSWORD","value":"private-\"fixture"},
{"id":"TOTP_1","type":"OTP","value":"otpauth://private-fixture"},
{"id":"notesPlain","type":"STRING","purpose":"NOTES"}]}' ;;
'item get two --vault v --account ACME --format json')
echo '{"id":"two","title":"Zebra","fields":[{"id":"password","purpose":"PASSWORD"}]}' ;;"#,
            );
            let manager = OnePassword {
                host: &host,
                executable: &executable,
            };
            let accounts = manager.accounts(soon()).expect("accounts");
            assert_eq!(accounts[0].id, "ACME");
            assert_eq!(accounts[0].name, "ada@example.com (acme.example.com)");

            let titles = |query| -> Vec<String> {
                let found = manager.find("ACME", query, soon()).expect("search");
                found.into_iter().map(|item| item.title).collect()
            };
            assert_eq!(titles(Query::Host("bank.example")), ["Acme Bank"]);
            assert_eq!(titles(Query::Text("ADA")), ["Acme Bank"]);
            assert_eq!(titles(Query::Text("e")), ["Acme Bank", "Zebra"]);

            let item = manager.item("ACME", "v", "one", soon()).expect("item");
            assert_eq!(item.username.as_deref(), Some("username"));
            assert_eq!(item.password, "password");
            assert_eq!(item.code.as_deref(), Some("TOTP_1"));
            assert!(!format!("{item:?}").contains("private-"));
            let empty = manager.item("ACME", "v", "two", soon());
            assert_eq!(empty.expect_err("no password").code, "secret_reference");
        }

        #[test]
        fn bitwarden_searches_with_its_session_and_names_fields_without_their_values() {
            let root = tempfile::tempdir().expect("fixture");
            let host = Profile(root.path().canonicalize().expect("absolute"));
            let executable = tool(
                &host.0,
                r#"'list items --url=https://bank.example --nointeraction')
test "$BW_SESSION" = synthetic-session || exit 3
echo '[{"id":"one","name":"Acme Bank","login":{"username":"ada","password":"private-fixture"}},
{"id":"card","name":"Card"}]' ;;
'list items --search=-acme --nointeraction') echo '[]' ;;
'get item one --nointeraction')
echo '{"id":"one","name":"Acme Bank","login":{"username":"","password":"private-fixture","uris":[{"uri":"https://bank.example"}]}}' ;;"#,
            );
            let manager = Bitwarden {
                host: &host,
                executable: &executable,
                session_entry: "session",
            };
            let found = manager
                .find(Query::Host("bank.example"), soon())
                .expect("search");
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].username.as_deref(), Some("ada"));
            let none = manager.find(Query::Text("-acme"), soon()).expect("search");
            assert_eq!(none, []);

            let item = manager.item("one", soon()).expect("item");
            assert_eq!(item.sites, ["https://bank.example"]);
            assert_eq!(item.username, None);
            assert!(!format!("{item:?}").contains("private-"));
        }
    }
}
