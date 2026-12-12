//! Explicit bounded reads of receipted containers; ordinary status never spawns Docker.

#[cfg(unix)]
use super::{Command, Object, Plan, Receipt, process, resources};
use super::{Error, Result};
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use serde_json::{Value, json};
use std::time::Duration;
#[cfg(unix)]
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub(crate) workspace: String,
    pub(crate) execution: String,
    pub(crate) target: Option<String>,
    pub(crate) service: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Query {
    Select,
    Stats,
    Logs {
        since: Option<String>,
        tail: Option<u64>,
        stream: String,
        cursor: Option<String>,
        limit: Option<u64>,
    },
}

/// Immutable target resolution grants no resource authority and works after stop.
pub(crate) fn select<'a>(
    state: &'a crate::workspaces::model::Registry,
    selection: &Selection,
) -> Result<(&'a String, &'a String)> {
    let workspace = crate::execution::coordination::select_workspace(state, &selection.workspace)?;
    let execution = state
        .executions
        .executions
        .get(&selection.execution)
        .filter(|e| e.workspace_id == workspace.id)
        .ok_or_else(|| Error::new("execution_missing", "select an execution in this workspace"))?;
    let candidates: Vec<_> = execution
        .nodes
        .union(&execution.service_references)
        .filter_map(|id| {
            let instance = state.executions.instances.get(id)?;
            let node = state.node_plans.get(id)?.services.get(&instance.target)?;
            node.compose.as_ref()?;
            if selection
                .target
                .as_ref()
                .is_some_and(|t| t != &instance.target)
            {
                return None;
            }
            Some((id, &instance.target))
        })
        .collect();
    let [(generation, target)] = candidates.as_slice() else {
        return Err(Error::new(
            "compose_target",
            "select one unambiguous owned Compose target with --target",
        ));
    };
    Ok((generation, target))
}

#[cfg(unix)]
impl crate::workspaces::engine::Engine {
    #[expect(
        clippy::too_many_lines,
        reason = "One snapshot binds execution, frozen plan and receipts before releasing the registry lock for bounded external reads"
    )]
    pub(crate) fn compose_read(&self, selection: &Selection, query: &Query) -> Result<Value> {
        let (generation, target, plan, command, receipt) = {
            let store = crate::workspaces::engine::lock(&self.store)?;
            let (generation, target) = select(&store.state, selection)?;
            // Retries can resolve stopped executions before normal command
            // admission returns their original outcome, including offline.
            if matches!(query, Query::Select) {
                return Ok(json!({"generation_id":generation,"target":target}));
            }
            let execution = store
                .state
                .executions
                .executions
                .get(&selection.execution)
                .filter(|e| {
                    e.manager_id == self.manager_id && !e.phase.terminal() && !e.references_released
                })
                .ok_or_else(|| {
                    Error::new(
                        "execution_missing",
                        "select a live execution in this workspace",
                    )
                })?;
            let node = &store.state.node_plans[generation].services[target];
            let plan = node.compose.as_ref().expect("selected Compose target");
            let run = &store.state.runs[generation];
            if run.manager_id != self.manager_id
                || run.stop_requested
                || matches!(
                    run.state,
                    crate::workspaces::model::RuntimeState::Stopped
                        | crate::workspaces::model::RuntimeState::Stopping
                        | crate::workspaces::model::RuntimeState::RecoveryRequired
                )
            {
                return Err(Error::new(
                    "compose_not_running",
                    "selected generation is stopping or unavailable",
                ));
            }
            let stored = crate::execution::process::plan::verify_storage(&run.plan_path)?;
            if stored.workspace_id != execution.workspace_id
                || stored.root_id != store.root_id
                || stored.generation_id != *generation
                || stored.plan_digest != run.plan_digest
            {
                return Err(Error::new(
                    "compose_receipt_mismatch",
                    "generation storage differs from selected execution",
                ));
            }
            let receipt = run.services[target]
                .report
                .as_ref()
                .and_then(|r| r.compose.as_ref())
                .filter(|r| r.sealed && r.creation_settled)
                .ok_or_else(|| {
                    Error::new(
                        "compose_not_running",
                        "group has no settled container receipts",
                    )
                })?;
            if selection
                .service
                .as_ref()
                .is_some_and(|s| plan.model["services"].get(s).is_none())
            {
                return Err(Error::new(
                    "compose_service",
                    "service is not in the frozen group",
                ));
            }
            (
                generation.clone(),
                target.clone(),
                plan.clone(),
                node.command.clone(),
                receipt.clone(),
            )
        };
        let objects: Vec<_> = receipt
            .containers
            .values()
            .filter(|c| {
                selection
                    .service
                    .as_ref()
                    .is_none_or(|s| c.labels.get("com.docker.compose.service") == Some(s))
            })
            .collect();
        if objects.is_empty() {
            return Err(Error::new(
                "compose_container_missing",
                "selected container receipts are absent",
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(25);
        verify(&plan, &command, &objects, deadline)?;
        let mut result = match query {
            Query::Stats => stats(&plan, &command, &objects, deadline)?,
            Query::Logs {
                since,
                tail,
                stream,
                cursor,
                limit,
            } => {
                let [container] = objects.as_slice() else {
                    return Err(Error::new(
                        "compose_service",
                        "live logs require exactly one service",
                    ));
                };
                logs(
                    &plan,
                    &command,
                    &receipt,
                    container,
                    LogRequest {
                        since: since.as_deref(),
                        tail: *tail,
                        stream,
                        cursor: cursor.as_deref(),
                        limit: *limit,
                    },
                    deadline,
                )?
            }
            Query::Select => unreachable!("returned above"),
        };
        // A concurrent stop/replacement must not make a read appear to belong to
        // the previous container or engine. No resource names become authority.
        verify(&plan, &command, &objects, deadline)?;
        result["generation_id"] = json!(generation);
        result["target"] = json!(target);
        result["live"] = json!(true);
        Ok(result)
    }
}

#[cfg(unix)]
fn budget(deadline: Instant) -> Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(Error::new(
            "compose_timeout",
            "container read deadline exceeded",
        ));
    }
    Ok(remaining.min(Duration::from_secs(10)))
}

#[cfg(unix)]
fn verify(plan: &Plan, command: &Command, objects: &[&Object], deadline: Instant) -> Result<()> {
    plan.engine_with_timeout(command, budget(deadline)?)?;
    for batch in objects.chunks(resources::INSPECT_BATCH) {
        resources::diagnostic_containers(plan, command, batch, budget(deadline)?)?;
    }
    Ok(())
}

#[cfg(unix)]
fn stats(plan: &Plan, command: &Command, objects: &[&Object], deadline: Instant) -> Result<Value> {
    let mut args = vec![
        "container",
        "stats",
        "--no-stream",
        "--no-trunc",
        "--format",
        "{{json .}}",
    ];
    args.extend(objects.iter().map(|c| c.id.as_str()));
    let bytes = process::run(command, &plan.endpoint, &args, budget(deadline)?, &|| false)?;
    stats_rows(&bytes, objects)
}

#[cfg(unix)]
fn stats_rows(bytes: &[u8], objects: &[&Object]) -> Result<Value> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Error::new("compose_output", "stats are not UTF-8"))?;
    let mut rows = std::collections::BTreeMap::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let row: Value = serde_json::from_str(line)
            .map_err(|_| Error::new("compose_output", "invalid stats JSON"))?;
        let id = row["ID"]
            .as_str()
            .ok_or_else(|| Error::new("compose_output", "stats container ID missing"))?;
        let container = objects.iter().find(|c| c.id == id).ok_or_else(|| {
            Error::new(
                "compose_receipt_mismatch",
                "stats include an unowned container",
            )
        })?;
        let service = container
            .labels
            .get("com.docker.compose.service")
            .ok_or_else(|| Error::new("compose_output", "service label missing"))?;
        if ["CPUPerc", "MemUsage", "MemPerc", "PIDs"]
            .iter()
            .any(|field| row[*field].as_str().is_none_or(|s| s.len() > 128))
        {
            return Err(Error::new(
                "compose_output",
                "stats fields are missing or invalid",
            ));
        }
        let safe = json!({"id":id,"service":service,"cpu_percent":row["CPUPerc"],"memory":row["MemUsage"],"memory_percent":row["MemPerc"],"pids":row["PIDs"]});
        if rows.insert(service.clone(), safe).is_some() {
            return Err(Error::new("compose_output", "duplicate container stats"));
        }
    }
    Ok(
        json!({"containers":rows,"sample":"docker_no_stream","missing":objects.iter().filter(|c| !rows.values().any(|row| row["id"] == c.id)).map(|c| &c.id).collect::<Vec<_>>()}),
    )
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct LogRequest<'a> {
    since: Option<&'a str>,
    tail: Option<u64>,
    stream: &'a str,
    cursor: Option<&'a str>,
    limit: Option<u64>,
}

/// A timestamp bucket and the prefix already delivered from that bucket. Docker
/// timestamps can repeat; the prefix digest detects retention/rotation instead
/// of silently skipping bytes. Page limits may split a line or UTF-8 character.
#[cfg(unix)]
#[derive(Debug, Clone)]
struct LogPosition {
    at: String,
    offset: usize,
    prefix: [u8; 32],
}

#[cfg(unix)]
impl LogPosition {
    fn key(&self) -> Vec<u8> {
        [
            (self.offset as u64).to_be_bytes().as_slice(),
            &self.prefix,
            self.at.as_bytes(),
        ]
        .concat()
    }
    fn decode(key: &[u8]) -> std::result::Result<Self, canonic_mcp_kit::page::Error> {
        use canonic_mcp_kit::page::Error::InvalidCursor;
        if !(41..=75).contains(&key.len()) {
            return Err(InvalidCursor);
        }
        let offset = usize::try_from(u64::from_be_bytes(
            key[..8].try_into().map_err(|_| InvalidCursor)?,
        ))
        .map_err(|_| InvalidCursor)?;
        let at = std::str::from_utf8(&key[40..])
            .map_err(|_| InvalidCursor)?
            .to_owned();
        if offset > 4 * 1024 * 1024
            || !at
                .bytes()
                .all(|b| b.is_ascii_digit() || b"-T:.Z".contains(&b))
        {
            return Err(InvalidCursor);
        }
        Ok(Self {
            at,
            offset,
            prefix: key[8..40].try_into().map_err(|_| InvalidCursor)?,
        })
    }
}

#[cfg(unix)]
fn logs(
    plan: &Plan,
    command: &Command,
    receipt: &Receipt,
    container: &Object,
    input: LogRequest<'_>,
    deadline: Instant,
) -> Result<Value> {
    use canonic_mcp_kit::page::{self, Limits, Position, Request};
    let request = Request::from_cli_units(
        input.cursor,
        input.limit,
        Limits {
            default: 65536,
            max: 131_072,
            ..Limits::STANDARD
        },
    )?;
    if !matches!(input.stream, "stdout" | "stderr")
        || input.tail.is_some_and(|n| n == 0 || n > 10000)
    {
        return Err(Error::new(
            "invalid_arguments",
            "select stdout/stderr and tail 1–10000",
        ));
    }
    let scope = page::Scope::new(
        "compose_logs",
        page::digest(&serde_json::to_vec(&(
            receipt.engine.as_str(),
            &plan.generation,
            container,
            input.stream,
            input.since,
            input.tail,
        ))?),
    );
    let position: Option<LogPosition> = input
        .cursor
        .map(|cursor| match scope.decode(cursor)? {
            Position::Keyset(key) => LogPosition::decode(&key),
            Position::Offset(_) => Err(page::Error::InvalidCursor),
        })
        .transpose()?;
    let initial = lookback(input.since)?;
    let since = position
        .as_ref()
        .map_or(initial.as_str(), |p| p.at.as_str());
    let tail = if position.is_some() {
        "all".into()
    } else {
        input.tail.unwrap_or(200).to_string()
    };
    let bytes = log_bytes(
        plan,
        command,
        container,
        input.stream,
        since,
        &tail,
        deadline,
    )?;
    let limit = usize::try_from(request.limit.get()).unwrap_or(131_072);
    let (returned, mut next) = log_page(&bytes, position.as_ref(), since, limit)?;
    let running = receipt
        .statuses
        .values()
        .find(|s| s.id == container.id)
        .is_none_or(|s| matches!(s.state.as_str(), "running" | "paused" | "restarting"));
    let next = if running || returned.len() == limit {
        if position.is_none() && !returned.is_empty() {
            let bucket = timestamp_bucket(&bytes, &next.at);
            if returned.len() <= bucket.len() {
                // --tail may omit earlier records in this timestamp bucket.
                // Continuations read the whole bucket, so account for its
                // omitted prefix in the cursor without returning those bytes.
                let canonical = log_bytes(
                    plan,
                    command,
                    container,
                    input.stream,
                    &next.at,
                    "all",
                    deadline,
                )?;
                let prefix = timestamp_bucket(&canonical, &next.at)
                    .strip_suffix(bucket)
                    .ok_or_else(|| {
                        Error::new(
                            "invalid_cursor",
                            "container logs changed while normalizing the initial tail; restart the read",
                        )
                    })?;
                next.offset += prefix.len();
                next.prefix = page::digest(&canonical[..next.offset]);
            }
        }
        Some(scope.encode(&Position::Keyset(next.key()))?)
    } else {
        None
    };
    Ok(
        json!({"container_id":container.id,"service":container.labels.get("com.docker.compose.service"),"stream":input.stream,"bytes":crate::workspaces::base64::encode(&returned),"running":running,"next_cursor":next}),
    )
}

#[cfg(unix)]
fn log_bytes(
    plan: &Plan,
    command: &Command,
    container: &Object,
    stream: &str,
    since: &str,
    tail: &str,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let (stdout, stderr) = process::streams(
        command,
        &plan.endpoint,
        &[
            "container",
            "logs",
            "--timestamps",
            "--since",
            since,
            "--tail",
            tail,
            &container.id,
        ],
        budget(deadline)?,
    )?;
    Ok(if stream == "stdout" { stdout } else { stderr })
}

#[cfg(unix)]
fn timestamp_bucket<'a>(bytes: &'a [u8], at: &str) -> &'a [u8] {
    let end = bytes
        .split_inclusive(|b| *b == b'\n')
        .take_while(|line| timestamp(line) == Some(at))
        .map(<[u8]>::len)
        .sum();
    &bytes[..end]
}

#[cfg(unix)]
fn lookback(since: Option<&str>) -> Result<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::new("clock", "clock precedes epoch"))?;
    let Some(since) = since else {
        return Ok("0".into());
    };
    if timestamp(since.as_bytes()).is_some_and(|stamp| stamp == since) {
        return Ok(since.into());
    }
    let (digits, unit) = since
        .split_at_checked(since.len().saturating_sub(1))
        .ok_or_else(|| Error::new("invalid_arguments", "invalid since lookback"))?;
    let multiplier = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => 0,
    };
    let seconds = digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .filter(|n| *n > 0 && *n <= 7 * 86400)
        .ok_or_else(|| {
            Error::new(
                "invalid_arguments",
                "since must be an RFC3339 UTC timestamp or 1s–168h lookback",
            )
        })?;
    let absolute = now.saturating_sub(Duration::from_secs(seconds));
    Ok(format!(
        "{}.{:09}",
        absolute.as_secs(),
        absolute.subsec_nanos()
    ))
}

#[cfg(unix)]
fn timestamp(line: &[u8]) -> Option<&str> {
    let end = line.iter().position(|b| *b == b' ').unwrap_or(line.len());
    let text = std::str::from_utf8(&line[..end]).ok()?;
    (text.len() <= 35 && utc_time(text).is_some()).then_some(text)
}

/// Docker's UTC RFC3339 creation/start times, without locale or wall-clock I/O.
pub(super) fn utc_time(value: &str) -> Option<Duration> {
    if value.len() < 20 || !value.ends_with('Z') || value.as_bytes().get(10) != Some(&b'T') {
        return None;
    }
    if [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')]
        .iter()
        .any(|(at, byte)| value.as_bytes().get(*at) != Some(byte))
    {
        return None;
    }
    let number = |start, end| value.get(start..end)?.parse::<u64>().ok();
    let year = number(0, 4)?;
    let month = number(5, 7)?;
    let day = number(8, 10)?;
    let hour = number(11, 13)?;
    let minute = number(14, 16)?;
    let second = number(17, 19)?;
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let leap = u64::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0));
    let months = [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let index = usize::try_from(month - 1).ok()?;
    if day == 0 || day > months[index] {
        return None;
    }
    let days = 365 * (year - 1970) + ((year - 1) / 4 - 1969 / 4) - ((year - 1) / 100 - 1969 / 100)
        + ((year - 1) / 400 - 1969 / 400)
        + months[..index].iter().sum::<u64>()
        + day
        - 1;
    let fractional = value.get(19..value.len() - 1)?;
    let nanos = if fractional.is_empty() {
        0
    } else {
        let fraction = fractional.strip_prefix('.')?;
        if fraction.is_empty()
            || fraction.len() > 9
            || !fraction.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        fraction.parse::<u32>().ok()? * 10_u32.pow(u32::try_from(9 - fraction.len()).ok()?)
    };
    Some(Duration::new(
        days * 86400 + hour * 3600 + minute * 60 + second,
        nanos,
    ))
}

#[cfg(unix)]
fn log_page(
    bytes: &[u8],
    position: Option<&LogPosition>,
    since: &str,
    limit: usize,
) -> Result<(Vec<u8>, LogPosition)> {
    let invalid = || {
        Error::new(
            "invalid_cursor",
            "container logs rotated or timestamp boundary changed; restart the read",
        )
    };
    let start = position.map_or(0, |p| p.offset);
    if start > bytes.len() {
        return Err(invalid());
    }
    if let Some(position) = position.filter(|p| p.offset != 0)
        && (timestamp(bytes) != Some(position.at.as_str())
            || canonic_mcp_kit::page::digest(&bytes[..start]) != position.prefix)
    {
        return Err(invalid());
    }
    let end = start.saturating_add(limit).min(bytes.len());
    let mut anchor = since.to_owned();
    let mut bucket = 0;
    let mut offset = 0;
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if offset >= end {
            break;
        }
        let stamp = timestamp(line)
            .ok_or_else(|| Error::new("compose_output", "container logs lack Docker timestamps"))?;
        if stamp != anchor {
            anchor = stamp.into();
            bucket = offset;
        }
        offset += line.len();
    }
    let next = LogPosition {
        at: anchor,
        offset: end - bucket,
        prefix: canonic_mcp_kit::page::digest(&bytes[bucket..end]),
    };
    Ok((bytes[start..end].to_vec(), next))
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
