use super::{Entry, Host, Instant, Kind, Path, Query, Result, entry, invalid, unsupported};

pub(super) fn list(
    host: &dyn Host,
    database: &Path,
    password_entry: Option<&str>,
    key_file: Option<&Path>,
    query: Query<'_>,
    deadline: Instant,
) -> Result<Vec<Entry>> {
    match query {
        Query::Accounts => return Err(unsupported()),
        Query::Items { vault, .. } | Query::Fields { vault, .. } if vault != "database" => {
            return Err(invalid());
        }
        _ => {}
    }
    let db = crate::kdbx::unlock(host, database, password_entry, key_file, deadline)?;
    match query {
        Query::Vaults => Ok(vec![entry("database", "KeePass", Kind::Vault)?]),
        Query::Items { .. } => crate::kdbx::active_entries(&db)
            .take(4097)
            .map(|item| {
                entry(
                    &item.id().uuid().to_string(),
                    item.get_title().unwrap_or(""),
                    Kind::Item,
                )
            })
            .collect(),
        Query::Fields { item, .. } => {
            let login = crate::kdbx::active_entries(&db)
                .find(|value| value.id().uuid().to_string() == item)
                .ok_or_else(invalid)?;
            let mut fields = vec![];
            if login.get_username().is_some() {
                fields.push(entry("username", "Username", Kind::Username)?);
            }
            if login.get_password().is_some() {
                fields.push(entry("password", "Password", Kind::Password)?);
            }
            Ok(fields)
        }
        Query::Accounts => Err(unsupported()),
    }
}
