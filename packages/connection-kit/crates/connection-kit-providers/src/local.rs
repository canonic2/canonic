//! Field reads through installed vendor tools. No shell, clipboard or command templates.
use super::{
    Host, Resolver, Result, Settings, cli, error, home, id, keychain, parse_json, path_segments,
    secret_text, string,
};
use serde::{Deserialize, Serialize};
#[cfg(all(test, unix))]
mod tests;
use serde_json::Value;
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    time::Instant,
};

macro_rules! tool {
    ($name:ident, $id:literal, $auth:literal, $($field:ident: $ty:ty),+) => {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        pub(super) struct $name {
            executable: PathBuf,
            $($field: $ty),+
        }
        impl Settings for $name {
            const ID: &'static str = $id;
            const AUTHENTICATION: &'static [&'static str] = &[$auth];
        }
    }
}

tool!(OnePassword, "1password-cli", "desktop_login", account: String, reference: String);
tool!(Bitwarden, "bitwarden", "keychain_session", session_entry: String, item: String, field: Field);
tool!(LastPass, "lastpass", "cli_login", item: String, field: Field);
tool!(Dashlane, "dashlane", "cli_login", item: String, field: Field);
tool!(ProtonPass, "proton-pass", "cli_login", share: String, item: String, field: Field);
tool!(ProtonOtp, "proton-pass-otp", "cli_login", share: String, item: String, field: String);

impl Resolver for ProtonOtp {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let field = id(&self.field)?;
        let args = [
            "item",
            "totp",
            "--share-id",
            id(&self.share)?,
            "--item-id",
            id(&self.item)?,
            "--field",
            field,
            "--output",
            "json",
        ];
        let data = cli::json(
            &self.executable,
            &args,
            Some(&home(host, ProtonPass::ID)?),
            &[],
            deadline,
        )?;
        super::otp(data[field].as_str().unwrap_or_default())
    }
}
tool!(NordPass, "nordpass", "cli_login", item: String, field: Field);
tool!(KeePass, "keepass", "key_file", database: PathBuf, key_file: PathBuf, entry: String, field: Field);
tool!(Sops, "sops", "local_keys", file: PathBuf, keys: Vec<String>);
tool!(Pulumi, "pulumi-esc", "cli_login", environment: String, property: String);

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Field {
    Username,
    Password,
}

impl Field {
    fn name(&self) -> &'static str {
        match self {
            Self::Username => "username",
            Self::Password => "password",
        }
    }
}

fn invalid() -> super::Error {
    error("secret_provider_config", "invalid provider reference")
}

fn absolute(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|_| path.is_absolute())
        .ok_or_else(invalid)
}

fn line(
    executable: &Path,
    args: &[&str],
    profile: Option<&Path>,
    deadline: Instant,
) -> Result<String> {
    let data = cli::output(executable, args, profile, &[], deadline)?;
    let value = data
        .strip_suffix(b"\r\n")
        .or_else(|| data.strip_suffix(b"\n"))
        .unwrap_or(&data);
    if value.is_empty() || value.contains(&b'\n') || value.contains(&b'\r') {
        return Err(error("secret_reference", "expected one nonempty line"));
    }
    secret_text(value)
}

impl Resolver for OnePassword {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let reference = self
            .reference
            .strip_suffix("?attribute=otp")
            .unwrap_or(&self.reference);
        super::one_password::reference(reference)?;
        let args = [
            "read",
            "--no-newline",
            "--account",
            id(&self.account)?,
            &self.reference,
        ];
        let value = secret_text(&cli::output(
            &self.executable,
            &args,
            Some(&home(host, Self::ID)?),
            &[],
            deadline,
        )?)?;
        if reference == self.reference {
            Ok(value)
        } else {
            super::otp(&value)
        }
    }
}

fn exact<'a>(reply: &'a Value, item: &str) -> Result<&'a Value> {
    let record = match reply.as_array().map(Vec::as_slice) {
        Some([record]) => record,
        None => reply,
        _ => return Err(error("secret_reference", "expected a single login")),
    };
    if record["id"] != item {
        return Err(error("secret_reference", "login ID did not match"));
    }
    Ok(record)
}

tool!(BitwardenOtp, "bitwarden-otp", "keychain_session", session_entry: String, item: String);

impl Resolver for BitwardenOtp {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let item = id(&self.item)?;
        let profile = home(host, Bitwarden::ID)?;
        let token = keychain::token(host, &self.session_entry)?;
        let session = [("BW_SESSION", token.as_str())];
        let data = cli::json(
            &self.executable,
            &["get", "item", item, "--nointeraction"],
            Some(&profile),
            &session,
            deadline,
        )?;
        exact(&data, item)?;
        let value = cli::output(
            &self.executable,
            &["get", "totp", item, "--nointeraction"],
            Some(&profile),
            &session,
            deadline,
        )?;
        super::otp(secret_text(&value)?.trim())
    }
}

impl Resolver for Bitwarden {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let args = ["get", "item", id(&self.item)?, "--nointeraction"];
        let profile = home(host, Self::ID)?;
        let token = keychain::token(host, &self.session_entry)?;
        let data = cli::json(
            &self.executable,
            &args,
            Some(&profile),
            &[("BW_SESSION", &token)],
            deadline,
        )?;
        string(
            &exact(&data, &self.item)?["login"][self.field.name()],
            "secret_reference",
        )
    }
}

impl Resolver for LastPass {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let args = ["show", "--json", "--color=never", id(&self.item)?];
        let data = cli::json(
            &self.executable,
            &args,
            Some(&home(host, Self::ID)?),
            &[],
            deadline,
        )?;
        string(
            &exact(&data, &self.item)?[self.field.name()],
            "secret_reference",
        )
    }
}

impl Resolver for Dashlane {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let item = self
            .item
            .strip_prefix('{')
            .and_then(|name| name.strip_suffix('}'))
            .unwrap_or(&self.item);
        id(item)?;
        let args = ["password", &format!("id={}", self.item), "-o", "json"];
        let data = cli::json(
            &self.executable,
            &args,
            Some(&home(host, Self::ID)?),
            &[],
            deadline,
        )?;
        let field = match self.field {
            Field::Username => "login",
            Field::Password => "password",
        };
        string(&exact(&data, &self.item)?[field], "secret_reference")
    }
}

impl Resolver for ProtonPass {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let args = [
            "item",
            "view",
            "--share-id",
            id(&self.share)?,
            "--item-id",
            id(&self.item)?,
            "--field",
            self.field.name(),
            "--output",
            "human",
        ];
        line(
            &self.executable,
            &args,
            Some(&home(host, Self::ID)?),
            deadline,
        )
    }
}

impl Resolver for NordPass {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        let args = ["item", "get", id(&self.item)?, "--field", self.field.name()];
        line(
            &self.executable,
            &args,
            Some(&home(host, Self::ID)?),
            deadline,
        )
    }
}

impl Resolver for KeePass {
    fn resolve(&self, _: &dyn Host, deadline: Instant) -> Result<String> {
        let field = match self.field {
            Field::Username => "UserName",
            Field::Password => "Password",
        };
        if self.entry.is_empty()
            || self.entry.starts_with('-')
            || self.entry.contains(char::is_control)
        {
            return Err(invalid());
        }
        line(
            &self.executable,
            &[
                "show",
                "--quiet",
                "--no-password",
                "--key-file",
                absolute(&self.key_file)?,
                "--show-protected",
                "--attributes",
                field,
                absolute(&self.database)?,
                &self.entry,
            ],
            None,
            deadline,
        )
    }
}

impl Resolver for Sops {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        if self.keys.is_empty() || self.keys.len() > 32 {
            return Err(invalid());
        }
        let mut path = String::new();
        for key in &self.keys {
            write!(path, "[\"{}\"]", id(key)?).expect("write to string");
        }
        let args = ["decrypt", "--extract", &path, absolute(&self.file)?];
        secret_text(&cli::output(
            &self.executable,
            &args,
            Some(&home(host, Self::ID)?),
            &[],
            deadline,
        )?)
    }
}

impl Resolver for Pulumi {
    fn resolve(&self, host: &dyn Host, deadline: Instant) -> Result<String> {
        if path_segments(&self.environment)?.len() != 3 {
            return Err(invalid());
        }
        for part in self.property.split('.') {
            id(part)?;
        }
        let args = [
            "env",
            "open",
            &self.environment,
            &self.property,
            "--format",
            "json",
        ];
        let data = cli::output(
            &self.executable,
            &args,
            Some(&home(host, Self::ID)?),
            &[],
            deadline,
        )?;
        string(&parse_json(&data)?, "secret_reference")
    }
}
