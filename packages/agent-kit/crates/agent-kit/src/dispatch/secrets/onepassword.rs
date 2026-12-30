//! Host-run `1Password` reads. Authorize the specific account and paths
//! first. The host supplies an approved executable, private environment,
//! bounded output, no logging and enforcement of the shared deadline.
use super::{Error, Secret};
use crate::dispatch::context::files::Bundle;
use std::{ffi::OsString, path::Path, time::Instant};

/// Private arguments for a single invocation. Never run through a shell.
pub struct Invocation {
    pub args: Vec<OsString>,
    pub deadline: Instant,
}

/// Do not include a failed process's output or command in diagnostics.
pub enum Response {
    Success(String),
    Failed,
    Timeout,
}

fn valid_account(account: &str) -> bool {
    account.len() <= 253
        && account.starts_with(|c: char| c.is_ascii_alphanumeric())
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Check the syntax admitted into an injection template. This does not
/// grant access to the named item, vault or field.
#[must_use]
pub fn valid(reference: &str) -> bool {
    let Some(rest) = reference.strip_prefix("op://") else {
        return false;
    };
    if rest.len() > 1019 {
        return false;
    }
    let path = if let Some((path, query)) = rest.split_once('?') {
        let Some((key, value)) = query.split_once('=') else {
            return false;
        };
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            || value.is_empty()
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return false;
        }
        path
    } else {
        rest
    };
    let mut count = 0;
    for part in path.split('/') {
        if part.is_empty()
            || part.trim() != part
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
        {
            return false;
        }
        count += 1;
    }
    (3..=4).contains(&count)
}

fn batch(
    account: &str,
    paths: &[&str],
    root: &Path,
    deadline: Instant,
    run: &mut impl FnMut(Invocation) -> Response,
) -> Result<Option<Vec<Option<Secret>>>, Error> {
    use std::fmt::Write;
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| Error::Provider)?;
    let marker = format!("__{:032x}__", u128::from_be_bytes(nonce));
    let mut template = String::new();
    for path in paths {
        let _ = write!(template, "{{{{ {path} }}}}{marker}");
    }
    let file = Bundle::prepare(root, crate::storage::LIMIT, &template, |_| Ok(None))
        .map_err(|_| Error::Files)?;
    let path = file.verify().map_err(|_| Error::Files)?.context.as_os_str();
    if Instant::now() >= deadline {
        return Err(Error::Provider);
    }
    let reply = run(Invocation {
        args: vec![
            "--cache=false".into(),
            "inject".into(),
            format!("--account={account}").into(),
            "-i".into(),
            path.into(),
        ],
        deadline,
    });
    let output = match reply {
        Response::Timeout => return Err(Error::Provider),
        Response::Failed => return Ok(None),
        Response::Success(output) => output,
    };
    if Instant::now() >= deadline || output.len() as u64 > crate::storage::LIMIT {
        return Err(Error::Provider);
    }
    let mut parts = output.split(&marker);
    let mut answers = Vec::with_capacity(paths.len());
    for _ in paths {
        let Some(value) = parts.next() else {
            return Ok(None);
        };
        answers.push(Secret::new(value.to_owned()).ok());
    }
    if !parts.next().is_some_and(|end| end.trim().is_empty()) || parts.next().is_some() {
        return Ok(None);
    }
    Ok(Some(answers))
}

/// Resolve already approved paths in input order. A failed or ambiguous
/// batch can fall back to individual reads. A timeout never retries.
/// A private parent directory is required for multi-value templates.
/// The runner must kill overdue processes and keep output private.
///
/// # Errors
/// Invalid requests, oversized batches, expired batch reads and unavailable
/// private storage return a content-free error. Single failures return None.
pub fn read(
    account: &str,
    paths: &[&str],
    root: &Path,
    deadline: Instant,
    mut run: impl FnMut(Invocation) -> Response,
) -> Result<Vec<Option<Secret>>, Error> {
    if !valid_account(account) || !paths.iter().all(|p| valid(p)) {
        return Err(Error::Invalid);
    }
    if paths.len() > 1024 {
        return Err(Error::Limit);
    }
    if paths.len() > 1
        && let Some(values) = batch(account, paths, root, deadline, &mut run)?
    {
        return Ok(values);
    }
    let mut values = Vec::with_capacity(paths.len());
    let mut remaining = crate::storage::LIMIT;
    for path in paths {
        if Instant::now() >= deadline {
            break;
        }
        let reply = run(Invocation {
            args: vec![
                "--cache=false".into(),
                "read".into(),
                format!("--account={account}").into(),
                "--no-newline".into(),
                (*path).into(),
            ],
            deadline,
        });
        if Instant::now() >= deadline {
            break;
        }
        values.push(match reply {
            Response::Timeout => break,
            Response::Success(value) => {
                remaining = remaining
                    .checked_sub(value.len() as u64)
                    .ok_or(Error::Limit)?;
                Secret::new(value).ok()
            }
            Response::Failed => None,
        });
    }
    values.resize_with(paths.len(), || None);
    Ok(values)
}
