use super::{
    Entry, Host, Instant, Kind, Path, Query, Result, Status, Value, entry, error, id, invalid,
    rows, text, unsupported,
};
use crate::{agent, append_path, bearer, cli, keychain, origin};

pub(super) fn connect(
    host: &dyn Host,
    endpoint: &str,
    token_entry: &str,
    query: Query<'_>,
    deadline: Instant,
) -> Result<Vec<Entry>> {
    let mut url = origin(endpoint, "1Password")?;
    let mut parts = vec!["v1", "vaults"];
    match query {
        Query::Accounts => return Err(unsupported()),
        Query::Vaults => {}
        Query::Items { vault, .. } => parts.extend([vault, "items"]),
        Query::Fields { vault, item } => parts.extend([vault, "items", item]),
    }
    append_path(&mut url, &parts)?;
    let token = keychain::token(host, token_entry)?;
    project(query, &bearer(&agent(deadline)?, &url, &token)?)
}

fn invoke(
    host: &dyn Host,
    executable: &Path,
    arguments: &[&str],
    deadline: Instant,
) -> Result<Value> {
    crate::parse_json(&cli::output(
        executable,
        arguments,
        Some(&crate::home(host, "1password-cli")?),
        &[],
        deadline,
    )?)
}

pub(super) fn local(
    host: &dyn Host,
    executable: &Path,
    account: &str,
    query: Query<'_>,
    deadline: Instant,
) -> Result<Vec<Entry>> {
    let mut args = match query {
        Query::Accounts => vec!["account", "list"],
        Query::Vaults => vec!["vault", "list"],
        Query::Items { vault, .. } => vec!["item", "list", "--vault", vault],
        Query::Fields { vault, item } => vec!["item", "get", item, "--vault", vault],
    };
    if query != Query::Accounts {
        args.extend(["--account", id(account)?]);
    }
    args.extend(["--format", "json"]);
    project(query, &invoke(host, executable, &args, deadline)?)
}

pub(super) fn status(
    host: &dyn Host,
    executable: &Path,
    account: &str,
    deadline: Instant,
) -> Result<Status> {
    let data = invoke(
        host,
        executable,
        &["whoami", "--account", id(account)?, "--format", "json"],
        deadline,
    )?;
    verify_account(account, &data)
}

fn verify_account(account: &str, data: &Value) -> Result<Status> {
    let mut identifiers = ["account_uuid", "accountUuid"]
        .into_iter()
        .filter_map(|key| data.get(key))
        .peekable();
    if identifiers.peek().is_none() || !identifiers.all(|value| value.as_str() == Some(account)) {
        return Err(error(
            "secret_provider_unavailable",
            "unable to confirm 1Password account",
        ));
    }
    Ok(Status::Authenticated)
}

#[cfg(test)]
#[test]
fn status_is_bound_to_the_selected_account() {
    use serde_json::json;
    assert_eq!(
        verify_account("work", &json!({"account_uuid":"work"})).expect("confirmed"),
        Status::Authenticated
    );
    for bad in [
        json!({"user_uuid":"work","url":"https://example.com"}),
        json!({"account_uuid":"other"}),
        json!({"accountUuid":"other","account_uuid":"work"}),
    ] {
        assert!(verify_account("work", &bad).is_err());
    }
}

pub(super) fn project(query: Query<'_>, data: &Value) -> Result<Vec<Entry>> {
    match query {
        Query::Accounts => rows(data)?
            .iter()
            .map(|row| {
                entry(
                    text(row, "account_uuid")?,
                    text(row, "email")?,
                    Kind::Account,
                )
            })
            .collect(),
        Query::Vaults => rows(data)?
            .iter()
            .map(|row| entry(text(row, "id")?, text(row, "name")?, Kind::Vault))
            .collect(),
        Query::Items { vault, .. } => rows(data)?
            .iter()
            .map(|row| {
                if row["vault"]["id"] != vault {
                    return Err(invalid());
                }
                entry(text(row, "id")?, text(row, "title")?, Kind::Item)
            })
            .collect(),
        Query::Fields { vault, item } => {
            if data["vault"]["id"] != vault || data["id"] != item {
                return Err(invalid());
            }
            rows(&data["fields"])?
                .iter()
                .map(|row| {
                    let kind = match (row["purpose"].as_str(), row["type"].as_str()) {
                        (_, Some("OTP" | "TOTP")) => Kind::Otp,
                        (Some("USERNAME"), _) => Kind::Username,
                        (Some("PASSWORD"), _) => Kind::Password,
                        _ => Kind::Field,
                    };
                    let key = text(row, "id")?;
                    entry(key, row["label"].as_str().unwrap_or(key), kind)
                })
                .collect()
        }
    }
}
