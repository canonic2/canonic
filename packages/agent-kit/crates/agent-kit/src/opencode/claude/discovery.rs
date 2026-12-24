//! Optional discovery and model controls for private Claude Code children.
use super::{Failure, Probe, probe::window};
use crate::sessions::{Error, Exchange, InputMode, Limits, NativeProcess};
use serde_json::{Value, json};

/// An editable argument list for a private probe. The caller supplies
/// executable, directory, environment, account and isolation settings.
pub const ARGUMENTS: &[&str] = &[
    "--print",
    "--verbose",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--no-session-persistence",
];

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error(transparent)]
    Transport(#[from] Error),
    #[error(transparent)]
    Initialization(#[from] Failure),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Initialize,
    Measure,
}

pub struct Discovery {
    pub probe: Probe,
    /// A transport failure after initialization ends the probe. Retain
    /// prior measurements, without marking that binary fully probed.
    pub interrupted: Option<Error>,
}

fn frame(id: &str, request: &Value) -> Vec<u8> {
    let mut data = json!({"type":"control_request","request_id":id,"request":request})
        .to_string()
        .into_bytes();
    data.push(b'\n');
    data
}

async fn reply(exchange: &mut Exchange, id: &str) -> Result<Option<Value>, Error> {
    loop {
        let record = exchange.next_record().await?;
        match record["type"].as_str() {
            Some("system" | "auth_status" | "rate_limit_event" | "keep_alive") => continue,
            Some("control_response") => {}
            _ => return Err(Error::Response),
        }
        let response = &record["response"];
        if response["request_id"] != id {
            return Err(Error::Response);
        }
        return match response["subtype"].as_str() {
            Some("success") => Ok(Some(response["response"].clone())),
            Some("error") => Ok(None),
            _ => Err(Error::Response),
        };
    }
}

/// Change one live setting between turns. Validate the model and
/// effort against the active account's inventory before applying.
#[derive(Clone, Copy)]
pub enum Setting<'a> {
    Model(&'a str),
    Effort(Option<&'a str>),
}

/// Apply a control request on an idle private stream. On success the
/// same child can be returned to its exclusive lease. Use a fresh
/// request ID for each change.
///
/// # Errors
/// A rejection, unrelated response, timeout or malformed setting
/// retires the child and returns a sanitized error.
pub async fn change(
    child: NativeProcess,
    limits: Limits,
    id: &str,
    setting: Setting<'_>,
) -> Result<NativeProcess, Error> {
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 512
            && !s.starts_with('-')
            && !s.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    if !valid(id) {
        return Err(Error::Configuration);
    }
    let command = match setting {
        Setting::Model(model) if valid(model) => json!({"subtype":"set_model","model":model}),
        Setting::Effort(value) if value.is_none_or(valid) => {
            json!({"subtype":"apply_flag_settings","settings":{"effortLevel":value}})
        }
        _ => return Err(Error::Configuration),
    };
    let mut exchange = child.exchange(frame(id, &command), InputMode::Interactive, limits)?;
    reply(&mut exchange, id).await?.ok_or(Error::Response)?;
    exchange.finish().await?.ok_or(Error::Process)
}

async fn measure(exchange: &mut Exchange, probe: &mut Probe) -> Result<(), Error> {
    for (index, row) in probe.models.iter_mut().enumerate() {
        let id = format!("select-{index}");
        exchange
            .send(&frame(&id, &json!({"subtype":"set_model","model":row.id})))
            .await?;
        if reply(exchange, &id).await?.is_none() {
            continue;
        }
        let id = format!("usage-{index}");
        exchange
            .send(&frame(
                &id,
                &json!({"subtype":"get_context_usage","detail":"summary"}),
            ))
            .await?;
        if let Some(limit) = reply(exchange, &id)
            .await?
            .and_then(|data| data["rawMaxTokens"].as_u64())
            .filter(|n| window(*n))
        {
            row.context_window = Some(limit);
        }
    }
    Ok(())
}

/// Initialize without a user turn. Consume a fresh dedicated process,
/// keeping its input open only for control requests. All reads and writes
/// share one deadline and output budget. Dropping this future retires
/// the process. Individual model refusals leave their limits unchanged.
///
/// # Errors
/// Returns a sanitized failure on transport or protocol errors before
/// initialization, missing login, malformed data or incompatible version.
pub async fn discover(
    child: NativeProcess,
    limits: Limits,
    mode: Mode,
    custom_endpoint: bool,
) -> Result<Discovery, DiscoveryError> {
    let init = frame("catalog", &json!({"subtype":"initialize","hooks":{}}));
    let mut exchange = child.exchange(init, InputMode::Interactive, limits)?;
    let data = reply(&mut exchange, "catalog")
        .await?
        .ok_or(Error::Response)?;
    let mut probe = Probe::read(&data, custom_endpoint)?;
    let interrupted = if mode == Mode::Measure && probe.supports_context() {
        measure(&mut exchange, &mut probe).await.err()
    } else {
        None
    };
    Ok(Discovery { probe, interrupted })
}
