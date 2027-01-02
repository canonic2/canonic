use super::{
    Entry, Host, Instant, Kind, Path, Query, Result, Status, Value, entry, invalid, rows, text,
};
use crate::{cli, keychain};
use std::path::PathBuf;
use zeroize::Zeroizing;

pub(super) struct Client<'a> {
    executable: &'a Path,
    home: PathBuf,
    session: Zeroizing<String>,
    deadline: Instant,
}

impl<'a> Client<'a> {
    pub(super) fn new(
        host: &dyn Host,
        executable: &'a Path,
        session_entry: &str,
        deadline: Instant,
    ) -> Result<Self> {
        Ok(Self {
            executable,
            home: crate::home(host, "bitwarden")?,
            session: keychain::token(host, session_entry)?,
            deadline,
        })
    }

    fn run(&self, args: &[&str]) -> Result<Value> {
        cli::json(
            self.executable,
            args,
            Some(&self.home),
            &[("BW_SESSION", &self.session)],
            self.deadline,
        )
    }

    pub(super) fn sync(&self) -> Result<()> {
        cli::output(
            self.executable,
            &["sync", "--nointeraction"],
            Some(&self.home),
            &[("BW_SESSION", &self.session)],
            self.deadline,
        )?;
        Ok(())
    }

    pub(super) fn status(&self) -> Result<Status> {
        match self.run(&["status", "--nointeraction"])?["status"].as_str() {
            Some("unlocked") => Ok(Status::Authenticated),
            Some("locked") => Ok(Status::Locked),
            Some("unauthenticated") => Ok(Status::SignedOut),
            _ => Err(invalid()),
        }
    }

    pub(super) fn list(&self, query: Query<'_>) -> Result<Vec<Entry>> {
        match query {
            Query::Accounts => {
                let data = self.run(&["status", "--nointeraction"])?;
                if data["status"] == "unauthenticated" {
                    return Ok(Vec::new());
                }
                Ok(vec![entry(
                    text(&data, "userId")?,
                    text(&data, "userEmail")?,
                    Kind::Account,
                )?])
            }
            Query::Vaults => {
                let data = self.run(&["list", "folders", "--nointeraction"])?;
                rows(&data)?
                    .iter()
                    .map(|row| {
                        let key = if row["id"].is_null() {
                            "null"
                        } else {
                            text(row, "id")?
                        };
                        entry(key, text(row, "name")?, Kind::Vault)
                    })
                    .collect()
            }
            Query::Items { vault, .. } => {
                let data = self.run(&["list", "items", "--folderid", vault, "--nointeraction"])?;
                rows(&data)?
                    .iter()
                    .filter(|row| row["login"].is_object())
                    .map(|row| {
                        check_folder(row, vault)?;
                        entry(text(row, "id")?, text(row, "name")?, Kind::Item)
                    })
                    .collect()
            }
            Query::Fields { vault, item } => {
                let data = self.run(&["get", "item", item, "--nointeraction"])?;
                if data["id"] != item {
                    return Err(invalid());
                }
                check_folder(&data, vault)?;
                [
                    ("username", Kind::Username),
                    ("password", Kind::Password),
                    ("totp", Kind::Otp),
                ]
                .into_iter()
                .filter(|(name, _)| data["login"][*name].is_string())
                .map(|(name, kind)| entry(name, name, kind))
                .collect()
            }
        }
    }
}

fn check_folder(item: &Value, vault: &str) -> Result<()> {
    match item.get("folderId") {
        Some(Value::Null) if vault == "null" => Ok(()),
        Some(Value::String(id)) if id == vault => Ok(()),
        _ => Err(invalid()),
    }
}
