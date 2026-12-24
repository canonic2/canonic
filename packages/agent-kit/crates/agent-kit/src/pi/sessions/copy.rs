//! Independent, persisted Pi forks in a host-selected workspace.
use super::{
    Action, Choice, Client, Event, Identity, Outcome, Progress, Transition, changed, invalid,
};
use crate::{
    dispatch::history::scan::Stamp,
    pi::line,
    relay::{Result, error},
    sessions::{self, Exchange, InputMode, Limits},
    storage,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read},
    path::{Component, Path},
    process::Command,
};

/// Only the independent child receives these options.
#[derive(Clone, Copy)]
pub enum Preset {
    /// Disable tools and extensions for the copy.
    Minimal,
    /// Retain the application's own settings. A dialog stops this operation.
    Configured,
}

fn transport(reason: &sessions::Error) -> crate::relay::Error {
    let code = match reason {
        sessions::Error::Timeout => "pi_timeout",
        sessions::Error::Limit => "pi_limit",
        _ => "pi_process",
    };
    error(
        code,
        "Pi copy interrupted. Reconcile the destination before retrying",
    )
}

fn absolute(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir))
}

fn path(identity: &Identity) -> Result<&Path> {
    identity.check()?;
    let file = Path::new(identity.file.as_deref().ok_or_else(invalid)?);
    if !absolute(file) {
        return Err(invalid());
    }
    Ok(file)
}

// Only read the first bounded JSON line. Never follow paths in the header.
fn header(identity: &Identity) -> Result<(Value, Stamp)> {
    const MAX: u64 = 64 * 1024;
    let file = storage::open_regular(path(identity)?)
        .map_err(|_| changed())?
        .ok_or_else(changed)?;
    let stamp = Stamp::new(&file.metadata().map_err(|_| changed())?).map_err(|_| changed())?;
    let mut bytes = Vec::new();
    BufReader::new((&file).take(MAX + 1))
        .read_until(b'\n', &mut bytes)
        .map_err(|_| changed())?;
    if bytes.len() as u64 > MAX {
        return Err(invalid());
    }
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if data["type"] != "session" || data["id"] != identity.session {
        return Err(changed());
    }
    stamp.verify(&file).map_err(|_| changed())?;
    Ok((data, stamp))
}

fn validate_child(
    identity: &Identity,
    parent: &Identity,
    directory: &Path,
    cwd: &Path,
) -> Result<()> {
    if identity.session == parent.session
        || identity.file == parent.file
        || path(identity)?.parent() != Some(directory)
    {
        return Err(changed());
    }
    let (data, _) = header(identity)?;
    if data["cwd"].as_str().map(Path::new) != Some(cwd)
        || data["parentSession"].as_str().map(Path::new) != Some(path(parent)?)
    {
        return Err(changed());
    }
    Ok(())
}

fn configure(
    command: &mut Command,
    directory: &Path,
    source: &Identity,
    preset: Preset,
) -> Result<()> {
    if !absolute(directory)
        || storage::safe(directory).is_err()
        || directory
            .read_dir()
            .map_err(|_| invalid())?
            .next()
            .is_some()
    {
        return Err(invalid());
    }
    for arg in command.get_args() {
        let arg = arg.to_str().ok_or_else(invalid)?;
        let field = arg.split_once('=').map_or(arg, |(flag, _)| flag);
        if matches!(
            field,
            "--" | "--mode"
                | "--fork"
                | "--session"
                | "--session-dir"
                | "--session-id"
                | "--no-session"
                | "--resume"
                | "-r"
                | "--continue"
                | "-c"
                | "--print"
                | "-p"
        ) || (matches!(preset, Preset::Minimal)
            && matches!(field, "--extension" | "-e" | "--tools"))
        {
            return Err(invalid());
        }
    }
    if matches!(preset, Preset::Minimal) {
        command.args(["--no-extensions", "--no-tools"]);
    }
    command
        .arg("--session-dir")
        .arg(directory)
        .arg("--fork")
        .arg(path(source)?);
    Ok(())
}

fn notification(event: &Event) -> Result<()> {
    if matches!(event, Event::Notification(_)) {
        Ok(())
    } else {
        Err(invalid())
    }
}

async fn initial(client: &mut Client, exchange: &mut Exchange) -> Result<Identity> {
    loop {
        let record = exchange
            .next_record()
            .await
            .map_err(|reason| transport(&reason))?;
        match client.control_event(record)? {
            Event::Response(reply) => return Identity::read(&reply["data"]),
            other => notification(&other)?,
        }
    }
}

async fn historical(
    client: &mut Client,
    exchange: &mut Exchange,
    copy: Identity,
    action: Action,
) -> Result<Outcome> {
    let (mut transition, first) = Transition::begin(client, copy, action)?;
    exchange
        .send(&line(&first)?)
        .await
        .map_err(|reason| transport(&reason))?;
    loop {
        let record = exchange
            .next_record()
            .await
            .map_err(|reason| transport(&reason))?;
        match transition.receive(record)? {
            Progress::Send(next) => {
                exchange
                    .send(&line(&next)?)
                    .await
                    .map_err(|reason| transport(&reason))?;
            }
            Progress::Other(other) => notification(&other)?,
            Progress::Ready => return transition.finish(),
        }
    }
}

/// Fork an authorized, quiescent session using a separate process. Supply
/// a trusted command with the absolute destination cwd and a new, empty
/// private session directory. Set the environment and account explicitly.
/// An optional choice starts a second branch before that exact user entry.
///
/// # Errors
/// Refuses conflicting options, unexpected dialogs, transport failures and
/// unverified files. A failure or cancellation can leave private files in
/// the directory. The application owns cleanup, retention and adoption.
pub async fn create(
    mut command: Command,
    source: &Identity,
    directory: &Path,
    before: Option<Choice>,
    preset: Preset,
    limits: Limits,
) -> Result<Outcome> {
    if limits.record_bytes == 0
        || !(1..u64::MAX).contains(&limits.output_bytes)
        || limits.timeout.is_none_or(|budget| {
            budget.is_zero() || std::time::Instant::now().checked_add(budget).is_none()
        })
    {
        return Err(invalid());
    }
    let action = before.map(Action::Fork);
    if let Some(ref request) = action {
        request.validate(source)?;
    }
    configure(&mut command, directory, source, preset)?;
    let cwd = command
        .get_current_dir()
        .filter(|p| absolute(p))
        .ok_or_else(invalid)?
        .to_owned();
    let (_, stamp) = header(source)?;
    let (mut client, process) = Client::spawn(command).map_err(|reason| transport(&reason))?;
    let first = client.command("get_state", json!({}))?;
    let mut exchange = process
        .exchange(line(&first)?, InputMode::Interactive, limits)
        .map_err(|reason| transport(&reason))?;
    let copy = initial(&mut client, &mut exchange).await?;
    validate_child(&copy, source, directory, &cwd)?;
    let outcome = if let Some(request) = action {
        let result = historical(&mut client, &mut exchange, copy.clone(), request).await?;
        if let Outcome::Changed { identity, .. } = &result {
            if identity.session == source.session || identity.file == source.file {
                return Err(changed());
            }
            validate_child(identity, &copy, directory, &cwd)?;
        }
        result
    } else {
        Outcome::Changed {
            identity: copy,
            draft: None,
        }
    };
    drop(
        exchange
            .finish()
            .await
            .map_err(|reason| transport(&reason))?,
    );
    if header(source)?.1 != stamp {
        return Err(changed());
    }
    Ok(outcome)
}
