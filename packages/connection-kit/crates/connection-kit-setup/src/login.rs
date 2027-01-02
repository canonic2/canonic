//! What is written to the settings folder for one login. It holds no secret and
//! nothing that differs between computers.

use crate::{Error, Result, manager::Manager, saved::typed_entry};
use canonic_connection_kit_credentials::Credential;
use canonic_connection_kit_oauth::is_loopback;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use url::Url;

const VERSION: u32 = 1;
const MAX_PAGE: usize = 2048;
const MAX_SELECTOR: usize = 1000;
const MAX_SIGNED_IN: usize = 100;
/// The credential store entry with the Bitwarden session key, which every
/// Bitwarden login of an application shares.
pub(crate) const BITWARDEN_SESSION: &str = "bitwarden.session";

/// The sign-in page of one website and where its password is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    version: u32,
    page: String,
    form: Form,
    signed_in: String,
    pub(crate) source: Source,
}

/// CSS selectors for the sign-in form, each matching one element.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Form {
    /// Missing when the site asks only for a password.
    pub username: Option<String>,
    pub password: String,
    /// The button that sends the form.
    pub submit: String,
}

impl Form {
    pub(crate) fn is_valid(&self) -> bool {
        [
            self.username.as_ref(),
            Some(&self.password),
            Some(&self.submit),
        ]
        .into_iter()
        .flatten()
        .all(|selector| is_plain(selector, MAX_SELECTOR))
    }
}

/// Whether `text` is one line of at most `limit` bytes.
fn is_plain(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && text.len() <= limit && !text.contains(char::is_control)
}

/// Read the text that shows only after signing in.
pub(crate) fn signed_in(text: &str) -> Option<&str> {
    Some(text.trim()).filter(|text| is_plain(text, MAX_SIGNED_IN))
}

/// Where the username, password and one-time code come from. Items are named
/// by ID, so renaming one in the password manager changes nothing here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum Source {
    /// Typed by the person and kept in this computer's credential store.
    Typed {
        username: bool,
    },
    #[serde(rename = "1password")]
    OnePassword {
        account: String,
        vault: String,
        item: String,
        /// Field IDs. The code is a field that gives one-time codes.
        username: Option<String>,
        password: String,
        code: Option<String>,
    },
    Bitwarden {
        item: String,
        username: bool,
    },
    #[serde(rename = "lastpass")]
    LastPass {
        item: String,
    },
    Dashlane {
        item: String,
    },
    ProtonPass {
        share: String,
        item: String,
    },
    #[serde(rename = "nordpass")]
    NordPass {
        item: String,
    },
}

impl Login {
    /// Settings for a form found on `page`. [`signed_in`] has read its text.
    pub(crate) fn new(page: &Url, form: Form, signed_in: &str, source: Source) -> Self {
        Self {
            version: VERSION,
            page: page.as_str().to_owned(),
            form,
            signed_in: signed_in.to_owned(),
            source,
        }
    }

    /// The same login, recognized by other text after signing in.
    pub(crate) fn recognized_by(self, signed_in: &str) -> Self {
        Self {
            signed_in: signed_in.to_owned(),
            ..self
        }
    }

    /// The address of the sign-in page.
    #[must_use]
    pub fn page(&self) -> &str {
        &self.page
    }

    /// Where to enter the username and password on [`Self::page`].
    #[must_use]
    pub fn form(&self) -> &Form {
        &self.form
    }

    /// Text the site shows only after signing in, in any letter case.
    #[must_use]
    pub fn signed_in(&self) -> &str {
        &self.signed_in
    }

    /// The only origin this login may be used on, such as `https://example.com`.
    #[must_use]
    pub fn origin(&self) -> String {
        Url::parse(&self.page).map_or_else(
            |_| String::new(),
            |page| page.origin().ascii_serialization(),
        )
    }

    pub(crate) fn decode(name: &str, contents: &[u8]) -> Result<Self> {
        serde_json::from_slice::<Self>(contents)
            .ok()
            .filter(|login| {
                login.version == VERSION
                    && address(&login.page).is_ok_and(|page| page.as_str() == login.page)
                    && login.form.is_valid()
                    && signed_in(&login.signed_in) == Some(login.signed_in.as_str())
            })
            .ok_or_else(|| Error::Unreadable(name.to_owned()))
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut text = serde_json::to_vec_pretty(self).expect("plain settings always serialize");
        text.push(b'\n');
        text
    }

    /// Identifies these exact settings, whatever the layout of their file.
    pub(crate) fn fingerprint(&self) -> String {
        let text = serde_json::to_vec(self).expect("plain settings always serialize");
        let mut hex = String::with_capacity(64);
        for byte in Sha256::digest(text) {
            write!(hex, "{byte:02x}").expect("write to string");
        }
        hex
    }

    /// The reader for each part, using the password manager's `program` on this
    /// computer.
    pub(crate) fn credential(&self, name: &str, program: Option<&str>) -> Result<Credential> {
        let typed = |part: &str| {
            let entry = typed_entry(name, &self.fingerprint(), part);
            json!({"kind": "keychain", "entry": entry})
        };
        let (username, password, code) = self.source.readers(typed, program);
        serde_json::from_value(json!({
            "type": "login", "username": username, "password": password, "otp": code,
        }))
        .map_err(|_| Error::Unreadable(name.to_owned()))
    }
}

impl Source {
    pub(crate) fn manager(&self) -> Option<Manager> {
        Some(match self {
            Self::Typed { .. } => return None,
            Self::OnePassword { .. } => Manager::OnePassword,
            Self::Bitwarden { .. } => Manager::Bitwarden,
            Self::LastPass { .. } => Manager::LastPass,
            Self::Dashlane { .. } => Manager::Dashlane,
            Self::ProtonPass { .. } => Manager::ProtonPass,
            Self::NordPass { .. } => Manager::NordPass,
        })
    }

    /// The password manager's ID for the item.
    pub(crate) fn item(&self) -> Option<&str> {
        match self {
            Self::Typed { .. } => None,
            Self::OnePassword { item, .. }
            | Self::Bitwarden { item, .. }
            | Self::LastPass { item }
            | Self::Dashlane { item }
            | Self::ProtonPass { item, .. }
            | Self::NordPass { item } => Some(item),
        }
    }

    /// Provider settings for the username, password and one-time code. `typed`
    /// gives them for a part the person typed.
    fn readers(
        &self,
        typed: impl Fn(&str) -> Value,
        program: Option<&str>,
    ) -> (Option<Value>, Value, Option<Value>) {
        let by_id = |kind: &str, item: &str| {
            let read = |field: &str| json!({"kind": kind, "executable": program, "item": item, "field": field});
            (Some(read("username")), read("password"), None)
        };
        match self {
            Self::Typed { username } => {
                (username.then(|| typed("username")), typed("password"), None)
            }
            Self::OnePassword {
                account,
                vault,
                item,
                username,
                password,
                code,
            } => {
                let read = |field: &str, kind: &str| {
                    json!({
                        "kind": "1password-cli", "executable": program, "account": account,
                        "reference": format!("op://{vault}/{item}/{field}{kind}"),
                    })
                };
                (
                    username.as_deref().map(|field| read(field, "")),
                    read(password, ""),
                    code.as_deref().map(|field| read(field, "?attribute=otp")),
                )
            }
            Self::Bitwarden { item, username } => {
                let read = |field: &str| {
                    json!({
                        "kind": "bitwarden", "executable": program,
                        "session_entry": BITWARDEN_SESSION, "item": item, "field": field,
                    })
                };
                (username.then(|| read("username")), read("password"), None)
            }
            Self::LastPass { item } => by_id("lastpass", item),
            Self::Dashlane { item } => by_id("dashlane", item),
            Self::NordPass { item } => by_id("nordpass", item),
            Self::ProtonPass { share, item } => {
                let read = |field: &str| {
                    json!({
                        "kind": "proton-pass", "executable": program,
                        "share": share, "item": item, "field": field,
                    })
                };
                (Some(read("username")), read("password"), None)
            }
        }
    }
}

/// Read a sign-in page address. The scheme may be left out.
pub(crate) fn address(text: &str) -> Result<Url> {
    let text = text.trim();
    let mut page = if text.contains("://") {
        Url::parse(text)
    } else {
        Url::parse(&format!("https://{text}"))
    }
    .map_err(|_| Error::InvalidPage)?;
    page.set_fragment(None);
    let secure = page.scheme() == "https"
        || (page.scheme() == "http" && page.host_str().is_some_and(is_loopback));
    if !secure
        || !page.username().is_empty()
        || page.password().is_some()
        || page.as_str().len() > MAX_PAGE
    {
        return Err(Error::InvalidPage);
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_address_is_completed_and_kept_to_secure_sites() {
        for (text, page) in [
            (" bank.example ", "https://bank.example/"),
            (
                "bank.example:8443/login#top",
                "https://bank.example:8443/login",
            ),
            ("http://localhost:3000/in", "http://localhost:3000/in"),
        ] {
            assert_eq!(address(text).unwrap().as_str(), page);
        }
        for text in [
            "",
            "http://bank.example",
            "https://ada:private@bank.example",
            "ftp://bank.example",
            "file:///etc/hosts",
        ] {
            let error = address(text).unwrap_err();
            assert!(matches!(error, Error::InvalidPage), "{text}");
            assert!(!error.to_string().contains("private"));
        }
    }

    fn login(source: Source) -> Login {
        let form = Form {
            username: Some("#user".into()),
            password: "#password".into(),
            submit: "button".into(),
        };
        Login::new(&address("bank.example").unwrap(), form, "Sign out", source)
    }

    #[test]
    fn settings_from_another_version_or_with_an_unsafe_page_are_refused() {
        let login = login(Source::Typed { username: true });
        let text = String::from_utf8(login.encode()).unwrap();
        assert_eq!(Login::decode("bank", text.as_bytes()).unwrap(), login);
        for (from, to) in [
            ("\"#password\"", "\"\""),
            ("\"#user\"", "\"a\\nb\""),
            ("\"Sign out\"", "\" \""),
            ("\"version\": 1", "\"version\": 2"),
            ("https://", "http://"),
            ("\"typed\"", "\"other\""),
            ("\"page\"", "\"extra\": 1, \"page\""),
        ] {
            assert!(text.contains(from), "{from}");
            let edited = text.replace(from, to);
            assert!(Login::decode("bank", edited.as_bytes()).is_err(), "{to}");
        }
    }

    #[test]
    fn every_source_gives_readers_the_provider_accepts() {
        let id = || "abc".to_owned();
        for source in [
            Source::Typed { username: false },
            Source::OnePassword {
                account: id(),
                vault: id(),
                item: id(),
                username: Some(id()),
                password: id(),
                code: Some(id()),
            },
            Source::Bitwarden {
                item: id(),
                username: true,
            },
            Source::LastPass { item: id() },
            Source::Dashlane { item: id() },
            Source::ProtonPass {
                share: id(),
                item: id(),
            },
            Source::NordPass { item: id() },
        ] {
            let login = login(source);
            let decoded = Login::decode("bank", &login.encode()).unwrap();
            assert!(decoded.credential("bank", Some("/usr/bin/tool")).is_ok());
        }
    }
}
