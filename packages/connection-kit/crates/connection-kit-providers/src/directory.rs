//! Discovery for trusted account pickers. Never derive a directory from a delegated grant.
//! Even without values, names and item IDs are private account data.
use crate::{Host, Result, check_deadline, error, id};
use serde_json::Value;
use std::{path::Path, time::Instant};

mod bitwarden;
#[cfg(feature = "keepass-db")]
mod keepass;
mod one_password;
mod scoped;
#[cfg(test)]
mod tests;

/// Settings belong to the controller. Callers do not supply command arguments or endpoints.
#[derive(PartialEq, Eq)]
pub enum Directory<'a> {
    Connect {
        endpoint: &'a str,
        token_entry: &'a str,
    },
    OnePassword {
        executable: &'a Path,
        account: &'a str,
    },
    LastPass {
        executable: &'a Path,
    },
    Bitwarden {
        executable: &'a Path,
        session_entry: &'a str,
    },
    /// Only immediate item names in this KV v2 folder. Use an empty prefix for the root.
    VaultKv {
        endpoint: &'a str,
        token_entry: &'a str,
        namespace: Option<&'a str>,
        mount: &'a str,
        prefix: &'a str,
    },
    /// Static names in one config. The project is fixed by the controller.
    Doppler {
        project: &'a str,
        config: &'a str,
        token_entry: &'a str,
    },
    /// Vault and `OpenBao` token management. Renewal requires an explicit call.
    Vault {
        endpoint: &'a str,
        token_entry: &'a str,
        namespace: Option<&'a str>,
    },
    #[cfg(feature = "keepass-db")]
    KeePass {
        database: &'a Path,
        password_entry: Option<&'a str>,
        key_file: Option<&'a Path>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query<'a> {
    Accounts,
    Vaults,
    Items { vault: &'a str, search: &'a str },
    Fields { vault: &'a str, item: &'a str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Authenticated,
    Locked,
    SignedOut,
}

/// An allowlisted projection. No provider response, field value, URL or notes.
#[derive(PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub label: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Account,
    Vault,
    Item,
    Username,
    Password,
    Otp,
    Field,
}

/// A directory page contains at most 100 entries. The default is 50.
#[derive(Clone, Copy, Debug)]
pub struct Limit(usize);

impl Default for Limit {
    fn default() -> Self {
        Self(50)
    }
}

impl TryFrom<usize> for Limit {
    type Error = crate::Error;

    fn try_from(value: usize) -> Result<Self> {
        if (1..=100).contains(&value) {
            Ok(Self(value))
        } else {
            Err(error(
                "secret_provider_config",
                "directory limit must be between 1 and 100",
            ))
        }
    }
}

/// A keyset position is valid only for the original directory and query.
pub struct Position<'a> {
    host: &'a dyn Host,
    directory: &'a Directory<'a>,
    query: Query<'a>,
    after: String,
}

/// Ordered by ascending unique provider ID. The last page has no next position.
pub struct Page<'a> {
    pub items: Vec<Entry>,
    pub next: Option<Position<'a>>,
}

fn invalid() -> crate::Error {
    error(
        "secret_reference",
        "invalid or ambiguous directory metadata",
    )
}

fn unsupported() -> crate::Error {
    error(
        "secret_unsupported",
        "operation is not supported by this directory",
    )
}

fn text<'a>(object: &'a Value, key: &str) -> Result<&'a str> {
    object[key].as_str().ok_or_else(invalid)
}

fn rows(data: &Value) -> Result<&[Value]> {
    data.as_array()
        .filter(|items| items.len() <= 4096)
        .map(Vec::as_slice)
        .ok_or_else(invalid)
}

fn entry(key: &str, label: &str, kind: Kind) -> Result<Entry> {
    id(key)?;
    if label.len() > 512 || label.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(Entry {
        id: key.to_owned(),
        label: label.to_owned(),
        kind,
    })
}

impl Directory<'_> {
    /// Inspect availability without opening the vault or launching a program.
    #[must_use]
    pub fn supports(&self, query: Query<'_>) -> bool {
        match self {
            Self::Vault { .. } | Self::LastPass { .. } => false,
            Self::OnePassword { .. } | Self::Bitwarden { .. } => true,
            _ => query != Query::Accounts,
        }
    }

    #[must_use]
    pub fn can_refresh(&self) -> bool {
        matches!(
            self,
            Self::LastPass { .. }
                | Self::Bitwarden { .. }
                | Self::Vault { .. }
                | Self::VaultKv { .. }
        )
    }
    /// Query metadata once. Search text is filtered locally and never goes into argv.
    /// # Errors
    /// Refuses unsupported queries, malformed or ambiguous metadata, denial and timeout.
    pub fn list<'a>(
        &'a self,
        host: &'a dyn Host,
        query: Query<'a>,
        limit: Limit,
        position: Option<&Position<'_>>,
        deadline: Instant,
    ) -> Result<Page<'a>> {
        check_deadline(deadline)?;
        if position
            .is_some_and(|p| !std::ptr::eq(p.host, host) || p.directory != self || p.query != query)
        {
            return Err(error(
                "invalid_cursor",
                "restart the directory query without a position",
            ));
        }
        let filter = match query {
            Query::Items { vault, search } => {
                id(vault)?;
                if search.len() > 512 || search.chars().any(char::is_control) {
                    return Err(invalid());
                }
                (!search.is_empty()).then(|| search.to_lowercase())
            }
            Query::Fields { vault, item } => {
                id(vault)?;
                id(item)?;
                None
            }
            _ => None,
        };
        let mut result = match *self {
            Self::Connect {
                endpoint,
                token_entry,
            } => one_password::connect(host, endpoint, token_entry, query, deadline),
            Self::OnePassword {
                executable,
                account,
            } => one_password::local(host, executable, account, query, deadline),
            Self::Bitwarden {
                executable,
                session_entry,
            } => bitwarden::Client::new(host, executable, session_entry, deadline)?.list(query),
            Self::Vault { .. } | Self::LastPass { .. } => Err(unsupported()),
            Self::VaultKv {
                endpoint,
                token_entry,
                namespace,
                mount,
                prefix,
            } => scoped::Kv {
                endpoint,
                token_entry,
                namespace,
                mount,
                prefix,
            }
            .list(host, query, deadline),
            Self::Doppler {
                project,
                config,
                token_entry,
            } => scoped::doppler(host, project, config, token_entry, query, deadline),
            #[cfg(feature = "keepass-db")]
            Self::KeePass {
                database,
                password_entry,
                key_file,
            } => keepass::list(host, database, password_entry, key_file, query, deadline),
        }?;
        check_deadline(deadline)?;
        if result.len() > 4096 {
            return Err(invalid());
        }
        result.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        if result.windows(2).any(|pair| pair[0].id == pair[1].id) {
            return Err(invalid());
        }
        if let Some(position) = position {
            result.retain(|item| item.id > position.after);
        }
        if let Some(filter) = filter {
            result.retain(|item| item.label.to_lowercase().contains(&filter));
        }
        // IDs are <=128 ASCII bytes. Even escaped, 100 control-free 512-byte
        // labels plus IDs and kinds fit within the 256 KiB item budget.
        let next = (result.len() > limit.0).then(|| Position {
            host,
            directory: self,
            query,
            after: result[limit.0 - 1].id.clone(),
        });
        result.truncate(limit.0);
        check_deadline(deadline)?;
        Ok(Page {
            items: result,
            next,
        })
    }

    /// Probe live authorization. Transport failures stay distinct from signed-out accounts.
    /// # Errors
    /// Returns a safe provider error on denial, timeout or an inconclusive response.
    pub fn status(&self, host: &dyn Host, deadline: Instant) -> Result<Status> {
        check_deadline(deadline)?;
        let result = match *self {
            Self::Bitwarden {
                executable,
                session_entry,
            } => bitwarden::Client::new(host, executable, session_entry, deadline)
                .and_then(|client| client.status()),
            Self::OnePassword {
                executable,
                account,
            } => one_password::status(host, executable, account, deadline),
            Self::LastPass { executable } => {
                crate::cli::lastpass_status(executable, &crate::home(host, "lastpass")?, deadline)
                    .map(|()| Status::Authenticated)
            }
            Self::Vault {
                endpoint,
                token_entry,
                namespace,
            }
            | Self::VaultKv {
                endpoint,
                token_entry,
                namespace,
                ..
            } => crate::vault::lookup_token(host, endpoint, token_entry, namespace, deadline)
                .map(|()| Status::Authenticated),
            _ => self
                .list(host, Query::Vaults, Limit::default(), None, deadline)
                .map(|_| Status::Authenticated),
        };
        check_deadline(deadline)?;
        match result {
            Err(e) if e.code == "secret_sign_in_required" => Ok(Status::SignedOut),
            other => other,
        }
    }

    /// Explicitly sync a Bitwarden or `LastPass` vault or renew a Vault or `OpenBao` token.
    /// This never extends a local delegation. Other readers re-fetch on dispatch.
    /// # Errors
    /// Refuses unsupported operations, failed renewal or synchronization and late replies.
    pub fn refresh(&self, host: &dyn Host, deadline: Instant) -> Result<()> {
        check_deadline(deadline)?;
        match *self {
            Self::Bitwarden {
                executable,
                session_entry,
            } => bitwarden::Client::new(host, executable, session_entry, deadline)?.sync()?,
            Self::LastPass { executable } => {
                let home = crate::home(host, "lastpass")?;
                crate::cli::lastpass_status(executable, &home, deadline)?;
                crate::cli::output(
                    executable,
                    // A pending upload queue is independent of a remote rotation.
                    &["ls", "--sync=now", "--format=%ai", "--color=never"],
                    Some(&home),
                    &[],
                    deadline,
                )?;
            }
            Self::Vault {
                endpoint,
                token_entry,
                namespace,
            }
            | Self::VaultKv {
                endpoint,
                token_entry,
                namespace,
                ..
            } => crate::vault::renew_token(host, endpoint, token_entry, namespace, deadline)?,
            _ => return Err(unsupported()),
        }
        check_deadline(deadline)
    }
}
