//! Receipt-checked bounded reads shared by live and offline log inspection.

use crate::workspaces::model::{Registry, RuntimeState};
use crate::workspaces::{Error, Result, storage};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::io::{Read, Seek};
use std::path::Path;

pub(crate) struct Selection<'a> {
    pub workspace: &'a str,
    pub operation: Option<&'a str>,
    pub service: Option<&'a str>,
    pub stream: &'a str,
}

/// Selects a current workspace by name, address or ID, as `status` does. A retired
/// workspace's name can be reused, so its tombstone is reached only by exact workspace ID.
fn workspace<'a>(
    state: &'a Registry,
    selector: &str,
) -> Result<&'a crate::workspaces::model::Workspace> {
    #[cfg(unix)]
    if let Some(id) = crate::workspaces::model::exact_workspace_id(selector) {
        return state.workspace_by_id(id);
    }
    let current: Vec<_> = state
        .workspaces
        .values()
        .filter(|workspace| workspace.removal.is_none() && state.selects(workspace, selector))
        .collect();
    match current.as_slice() {
        [workspace] => Ok(workspace),
        [] => state.workspaces.get(selector).ok_or_else(|| {
            Error::new(
                "workspace_selection",
                "select one unambiguous registered workspace",
            )
        }),
        _ => Err(Error::new(
            "workspace_selection",
            "select one unambiguous registered workspace",
        )),
    }
}

fn selected<'a>(
    state: &'a Registry,
    input: &Selection<'_>,
) -> Result<(&'a crate::execution::process::model::Run, String)> {
    if !matches!(input.stream, "stdout" | "stderr") {
        return Err(Error::new("runtime_log", "select stdout or stderr"));
    }
    let workspace = workspace(state, input.workspace)?;
    match (input.operation, input.service) {
        (Some(operation), None) => {
            let operation = state
                .requests
                .get(operation)
                .map_or(operation, String::as_str);
            let run = state
                .operations
                .get(operation)
                .filter(|op| op.workspace_id == workspace.id)
                .and_then(|op| op.runtime_id.as_ref())
                .and_then(|id| state.runs.get(id))
                .ok_or_else(|| {
                    Error::new("runtime_log", "select a node operation ID from status")
                })?;
            let name = state
                .executions
                .instances
                .get(&run.id)
                .map_or_else(|| "command".into(), |instance| instance.target.clone());
            Ok((run, name))
        }
        (None, Some(service)) => {
            let candidates: Vec<_> = state
                .runs
                .find(crate::workspaces::model::Tag::Workspace, &workspace.id)
                .map(|(_, run)| run)
                .filter(|run| run.services.contains_key(service))
                .collect();
            let live: Vec<_> = candidates
                .iter()
                .copied()
                .filter(|run| run.state != RuntimeState::Stopped)
                .collect();
            let choices = if live.is_empty() { candidates } else { live };
            if choices.len() != 1 {
                return Err(Error::new(
                    "runtime_log",
                    "service history is absent or ambiguous; select an exact node operation ID from status",
                ));
            }
            Ok((choices[0], service.into()))
        }
        _ => Err(Error::new(
            "invocation",
            "select exactly one service or node operation",
        )),
    }
}

/// Live service output takes precedence. Otherwise consider every retained
/// generation so a service name still resolves after its run is archived.
fn service_history<'a>(
    root: &Path,
    state: &'a Registry,
    input: &Selection<'_>,
) -> Result<Cow<'a, Registry>> {
    use crate::workspaces::model::{HistoryKind, Tag};
    let (None, Some(service)) = (input.operation, input.service) else {
        return Ok(Cow::Borrowed(state));
    };
    let workspace = workspace(state, input.workspace)?;
    let has_live = state
        .runs
        .find(Tag::Workspace, &workspace.id)
        .any(|(_, run)| run.state != RuntimeState::Stopped && run.services.contains_key(service));
    if has_live
        || !state
            .history
            .find(Tag::Workspace, &workspace.id)
            .any(|(_, entry)| entry.kind == HistoryKind::Generation)
    {
        return Ok(Cow::Borrowed(state));
    }
    Ok(Cow::Owned(storage::history::with_workspace_history(
        state,
        root,
        &workspace.id,
    )?))
}

#[derive(Clone, Copy)]
pub(crate) enum Position {
    From(u64),
    Tail(u64),
}

pub(crate) fn read(
    root: &Path,
    state: &Registry,
    input: &Selection<'_>,
    position: Position,
    offline: bool,
) -> Result<Value> {
    let state = service_history(root, state, input)?;
    let (run, name) = selected(&state, input)?;
    let finished = offline
        || matches!(
            run.state,
            RuntimeState::Stopped | RuntimeState::RecoveryRequired
        );
    let offset = match position {
        Position::From(offset) => offset,
        Position::Tail(_) => 0,
    };
    let mut result = json!({"generation_id":run.id,"bytes":"","offset":offset,"size":0,"finished":finished,"live":!offline});
    if matches!(position, Position::Tail(_)) {
        result["truncated"] = json!(false);
    }
    if offline {
        result["observation"] = json!("offline");
    }
    if run.storage.is_none() {
        return Ok(result);
    }
    crate::execution::process::plan::verify_storage(&run.plan_path)?;
    let path = run
        .plan_path
        .parent()
        .expect("plan parent")
        .join(name)
        .join(format!("{}.log", input.stream));
    if !path.try_exists()? {
        return Ok(result);
    }
    storage::regular(&path)?;
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let (start, limit, rotated) = match position {
        Position::From(offset) => (
            if offset > size { 0 } else { offset },
            256 * 1024,
            offset > size,
        ),
        Position::Tail(limit) => {
            let limit = limit.min(256 * 1024);
            result["truncated"] = json!(size > limit);
            (size.saturating_sub(limit), limit, false)
        }
    };
    let mut bytes = Vec::new();
    if limit != 0 {
        file.seek(std::io::SeekFrom::Start(start))?;
        file.take(limit).read_to_end(&mut bytes)?;
    }
    let next = start + bytes.len() as u64;
    result["bytes"] = json!(crate::workspaces::base64::encode(&bytes));
    result["offset"] = json!(next);
    result["size"] = json!(size);
    result["rotated"] = json!(rotated);
    result["finished"] = json!(finished && next >= size);
    Ok(result)
}

pub(crate) fn tail(
    root: &Path,
    state: &Registry,
    input: &Selection<'_>,
    offline: bool,
) -> Result<Value> {
    let state = service_history(root, state, input)?;
    let (run, name) = selected(&state, input)?;
    let mut bytes = Vec::new();
    let mut size = 0;
    if run.storage.is_some() {
        crate::execution::process::plan::verify_storage(&run.plan_path)?;
        let path = run
            .plan_path
            .parent()
            .expect("plan parent")
            .join(&name)
            .join(format!("{}.log", input.stream));
        if path.try_exists()? {
            storage::regular(&path)?;
            let mut file = std::fs::File::open(path)?;
            size = file.metadata()?.len();
            file.seek(std::io::SeekFrom::Start(size.saturating_sub(64 * 1024)))?;
            file.take(64 * 1024).read_to_end(&mut bytes)?;
        }
    }
    Ok(
        json!({"generation_id":run.id,"service":name,"stream":input.stream,"tail_only":size>64*1024,"text":String::from_utf8_lossy(&bytes),"live":!offline,"observation":if offline {"offline"} else {"live"}}),
    )
}

/// Bytes are numbered from one. A key names the last returned byte (zero at
/// an empty live boundary), plus the exact log file's native identity.
pub(crate) fn page(
    root: &Path,
    state: &Registry,
    input: &Selection<'_>,
    cursor: Option<&str>,
    limit: Option<u64>,
    tail: Option<u64>,
    offline: bool,
) -> Result<Value> {
    use canonic_mcp_kit::page::{self, Limits, Position, Request};
    let limits = Limits {
        default: 65536,
        max: 131_072,
        ..Limits::STANDARD
    };
    let request = Request::from_cli_units(cursor, limit, limits)?;
    let state = service_history(root, state, input)?;
    let (run, name) = selected(&state, input)?;
    let scope = page::Scope::new(
        "process_logs",
        page::digest(&serde_json::to_vec(&(&run.id, &name, input.stream))?),
    );
    let path = run
        .plan_path
        .parent()
        .expect("plan parent")
        .join(&name)
        .join(format!("{}.log", input.stream));
    let stored = run.storage.is_some();
    if stored {
        crate::execution::process::plan::verify_storage(&run.plan_path)?;
    }
    let current = if stored { open_log(&path)? } else { None };
    let current_identity = current
        .as_ref()
        .map_or_else(|| vec![0; 16], |log| log.identity.clone());
    let cursor = decode_log_cursor(&scope, request.cursor.as_deref())?;
    let tail = tail
        .filter(|_| cursor.is_none())
        .map(|lines| {
            usize::try_from(lines)
                .ok()
                .filter(|lines| (1..=10_000).contains(lines))
                .ok_or_else(|| {
                    Error::new("invocation", "log tail must be between 1 and 10000 lines")
                })
        })
        .transpose()?;
    // The file the cursor names: the current log, or, after rotation, the
    // predecessor it was reading, with the identity of the next newer file.
    let (mut log, mut start, newer) = match cursor {
        None => (current, 0, None),
        Some((key, start)) if key == current_identity || (start == 0 && key == [0; 16]) => {
            (current, start, None)
        }
        Some((key, start)) if stored => {
            let (log, newer) = rotated_log(&path, &key, current_identity.clone())?
                .ok_or(page::Error::InvalidCursor)?;
            (Some(log), start, Some(newer))
        }
        Some(_) => return Err(page::Error::InvalidCursor.into()),
    };
    let identity = log
        .as_ref()
        .map_or_else(|| vec![0; 16], |log| log.identity.clone());
    let size = log.as_ref().map_or(0, |log| log.size);
    if start > size {
        return Err(page::Error::InvalidCursor.into());
    }
    let mut bytes = Vec::new();
    if let Some(log) = &mut log {
        if tail.is_some() {
            start = size.saturating_sub(request.limit.get());
        }
        log.file.seek(std::io::SeekFrom::Start(start))?;
        // Base64 and JSON overhead stay below 256 KiB even at the maximum.
        (&log.file)
            .take(request.limit.get())
            .read_to_end(&mut bytes)?;
    }
    if let Some(lines) = tail {
        let prefix = tail_prefix(&bytes, lines);
        bytes.drain(..prefix);
        start += prefix as u64;
    }
    let end = start + bytes.len() as u64;
    let running = !offline
        && !matches!(
            run.state,
            RuntimeState::Stopped | RuntimeState::RecoveryRequired
        );
    let position = |identity: Vec<u8>, at: u64| {
        scope.encode(&Position::Keyset(
            [identity, at.to_be_bytes().to_vec()].concat(),
        ))
    };
    let rotated = newer.is_some();
    let next = match newer {
        // A finished predecessor continues at the start of the next newer file.
        Some(newer) if end >= size => Some(position(newer, 0)?),
        Some(_) => Some(position(identity, end)?),
        None if end < size || running => Some(position(identity, end)?),
        None => None,
    };
    Ok(
        json!({"generation_id":run.id,"service":name,"stream":input.stream,
        "bytes":crate::workspaces::base64::encode(&bytes),"size":size,"running":running,"rotated":rotated,"next_cursor":next}),
    )
}

fn decode_log_cursor(
    scope: &canonic_mcp_kit::page::Scope,
    cursor: Option<&str>,
) -> Result<Option<(Vec<u8>, u64)>> {
    use canonic_mcp_kit::page::{Error::InvalidCursor, Position};
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let Position::Keyset(key) = scope.decode(cursor)? else {
        return Err(InvalidCursor.into());
    };
    let (identity, offset) = key.split_at_checked(16).ok_or(InvalidCursor)?;
    let offset = u64::from_be_bytes(offset.try_into().map_err(|_| InvalidCursor)?);
    Ok(Some((identity.to_vec(), offset)))
}

fn tail_prefix(bytes: &[u8], lines: usize) -> usize {
    let body = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    body.iter()
        .enumerate()
        .rev()
        .filter_map(|(index, byte)| (*byte == b'\n').then_some(index + 1))
        .nth(lines - 1)
        .unwrap_or(0)
}

struct Log {
    file: std::fs::File,
    identity: Vec<u8>,
    size: u64,
}

fn open_log(path: &Path) -> Result<Option<Log>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    storage::regular(path)?;
    let file = storage::options().read(true).open(path)?;
    let identity = file_identity(&file)?;
    let size = file.metadata()?.len();
    Ok(Some(Log {
        file,
        identity,
        size,
    }))
}

/// The retained predecessor (`.log.1`, then `.log.2`) whose identity is `key`,
/// with the identity of the file that replaced it. `None` when the file the
/// cursor named was replaced or rotated out of retention.
fn rotated_log(path: &Path, key: &[u8], mut newer: Vec<u8>) -> Result<Option<(Log, Vec<u8>)>> {
    for index in 1..=2 {
        let Some(log) = open_log(&path.with_extension(format!("log.{index}")))? else {
            return Ok(None);
        };
        if log.identity == key {
            return Ok(Some((log, newer)));
        }
        newer = log.identity;
    }
    Ok(None)
}

fn file_identity(file: &std::fs::File) -> Result<Vec<u8>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok([metadata.dev().to_be_bytes(), metadata.ino().to_be_bytes()].concat())
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(Error::new(
            "unsupported_platform",
            "native log identity is unavailable",
        ))
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "One receipt-checked fixture exercises continuation through live, stopped, replaced-file and rotated-file boundaries"
    )]
    fn byte_pages_reach_every_byte_keep_live_end_follow_rotation_and_refuse_replaced_file() {
        use crate::execution::process::{
            model::{GenerationReceipt, Run},
            plan,
        };
        use crate::workspaces::{
            engine::{Engine, lock},
            model::id,
        };
        let temp = assert_fs::TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let engine = Engine::open(&temp.path().join("profile")).unwrap();
        let operation = engine
            .reserve("logs".into(), &checkout, &checkout, &id().unwrap())
            .unwrap()
            .0;
        let store = lock(&engine.store).unwrap();
        let mut state = store.state.clone();
        let generation = id().unwrap();
        let data = store.root.join("workspaces").join(&operation.workspace_id);
        storage::directory(&data).unwrap();
        storage::directory(&data.join("generations")).unwrap();
        let directory = data.join("generations").join(&generation);
        storage::directory(&directory).unwrap();
        storage::directory(&directory.join("command")).unwrap();
        let receipt = GenerationReceipt {
            root_id: store.root_id.clone(),
            workspace_id: operation.workspace_id.clone(),
            generation_id: generation.clone(),
            plan_digest: "d".into(),
            root: storage::binding(&store.root).unwrap(),
            data: storage::binding(&data).unwrap(),
            directory: storage::binding(&directory).unwrap(),
            services: std::collections::BTreeMap::from([(
                "command".into(),
                storage::binding(&directory.join("command")).unwrap(),
            )]),
            paths: std::collections::BTreeMap::default(),
        };
        let path = directory.join("plan.json");
        plan::write_receipt(&path, &receipt).unwrap();
        let log = directory.join("command/stdout.log");
        let bytes: Vec<_> = (0..=255).cycle().take(70000).collect();
        storage::atomic(&log, &bytes).unwrap();
        let run:Run=serde_json::from_value(json!({"id":generation,"workspace_id":operation.workspace_id,"operation_id":operation.id,"manager_id":"owner","plan_path":path,"plan_digest":"d","inputs_digest":"d","environment_digest":"d","environment_keys":[],"state":"running","stop_requested":false,"services":{},"failure":null,"cleanup_errors":[],"storage":receipt})).unwrap();
        state.operations.get_mut(&operation.id).unwrap().runtime_id = Some(generation.clone());
        state.runs.insert(generation.clone(), run);
        let selection = Selection {
            workspace: &operation.workspace_id,
            operation: Some(&operation.id),
            service: None,
            stream: "stdout",
        };
        let page = |state: &Registry, selection: &Selection<'_>, cursor, limit, offline| {
            super::page(&store.root, state, selection, cursor, limit, None, offline)
        };
        let first = page(&state, &selection, None, None, false).unwrap();
        let mut complete =
            crate::workspaces::base64::decode(first["bytes"].as_str().unwrap()).unwrap();
        assert_eq!(complete.len(), 65536);
        let last = page(
            &state,
            &selection,
            first["next_cursor"].as_str(),
            None,
            false,
        )
        .unwrap();
        complete
            .extend(crate::workspaces::base64::decode(last["bytes"].as_str().unwrap()).unwrap());
        assert_eq!(complete, bytes);
        assert_eq!(last["running"], true);
        assert!(last["next_cursor"].is_string());
        let empty = page(
            &state,
            &selection,
            last["next_cursor"].as_str(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(empty["bytes"], "");
        state.runs.get_mut(&generation).unwrap().state = RuntimeState::Stopped;
        let end = page(
            &state,
            &selection,
            last["next_cursor"].as_str(),
            None,
            false,
        )
        .unwrap();
        assert!(end["next_cursor"].is_null());
        assert_eq!(end["running"], false);
        storage::atomic(&log, b"replacement").unwrap();
        assert_eq!(
            page(
                &state,
                &selection,
                last["next_cursor"].as_str(),
                None,
                false
            )
            .unwrap_err()
            .code,
            "invalid_cursor"
        );
        // Rotation renames the file being read: its cursor finishes the
        // predecessor, then continues at the start of the new file.
        let head = page(&state, &selection, None, Some(4), false).unwrap();
        assert_eq!(
            crate::workspaces::base64::decode(head["bytes"].as_str().unwrap()).unwrap(),
            b"repl"
        );
        std::fs::rename(&log, directory.join("command/stdout.log.1")).unwrap();
        storage::atomic(&log, b"fresh").unwrap();
        let rest = page(
            &state,
            &selection,
            head["next_cursor"].as_str(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            crate::workspaces::base64::decode(rest["bytes"].as_str().unwrap()).unwrap(),
            b"acement"
        );
        assert_eq!(rest["rotated"], true);
        let fresh = page(
            &state,
            &selection,
            rest["next_cursor"].as_str(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            crate::workspaces::base64::decode(fresh["bytes"].as_str().unwrap()).unwrap(),
            b"fresh"
        );
        assert_eq!(fresh["rotated"], false);
        assert!(fresh["next_cursor"].is_null());
        assert_eq!(
            page(&state, &selection, None, Some(0), false)
                .unwrap_err()
                .code,
            "invalid_arguments"
        );
    }

    #[test]
    fn a_reused_name_selects_the_current_workspace_and_an_id_still_reaches_the_tombstone() {
        let temp = assert_fs::TempDir::new().unwrap();
        let root = temp.path().join("profile");
        let checkout = temp.path().join("checkout");
        std::fs::create_dir(&checkout).unwrap();
        let engine = crate::workspaces::engine::Engine::open(&root).unwrap();
        let operation = engine
            .reserve(
                "feature".into(),
                &checkout,
                &checkout,
                &crate::workspaces::model::id().unwrap(),
            )
            .unwrap()
            .0;
        drop(engine);
        let mut state = storage::Store::snapshot(&root).unwrap();
        let mut retired = state.workspaces[&operation.workspace_id].clone();
        retired.id = crate::workspaces::model::id().unwrap();
        retired.removal = Some(crate::workspaces::model::Tombstone {
            operation_id: operation.id.clone(),
            removed_at: 0,
            checkout: "retained".into(),
        });
        state.workspaces.insert(retired.id.clone(), retired.clone());
        let selection = |workspace| Selection {
            workspace,
            operation: None,
            service: Some("web"),
            stream: "stdout",
        };
        // Both records match the name; only the current one is selected, so
        // the refusal is about its absent service history, not ambiguity.
        assert_eq!(
            tail(&root, &state, &selection("feature"), true)
                .unwrap_err()
                .code,
            "runtime_log"
        );
        assert_eq!(
            workspace(&state, "feature").unwrap().id,
            operation.workspace_id
        );
        assert_eq!(workspace(&state, &retired.id).unwrap().id, retired.id);
        state
            .workspaces
            .get_mut(&operation.workspace_id)
            .unwrap()
            .removal = retired.removal.clone();
        assert_eq!(
            workspace(&state, "feature").unwrap_err().code,
            "workspace_selection"
        );
    }
}
