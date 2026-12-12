//! Bounded reads of the exact native transcript supplied by a Claude hook.
//! The SDK's `SessionMessage` contract preserves API message IDs and usage. No
//! transcript discovery, prompt matching, payload storage or model call occurs.

use super::{
    Coverage, Granularity, Kind, Measurement, MeasurementSource, Outcome, Span, Tokens, derived_id,
    model_id,
    native_hooks::{child, observation_id, store_event},
    storage::Store,
};
use crate::workspaces::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

const MAX_READ: u64 = 8 * 1024 * 1024;
const MAX_LINE: usize = 2 * 1024 * 1024;

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    device: u64,
    inode: u64,
    offset: u64,
    skipping: bool,
}

pub(super) fn capture(
    root: &Path,
    execution: &str,
    session: &str,
    agent: Option<&str>,
    main: &Path,
    path: &Path,
) -> Result<()> {
    if !path.is_absolute() || path.extension().is_none_or(|ext| ext != "jsonl") {
        return Err(invalid());
    }
    let expected = agent.map_or_else(|| session.to_owned(), |agent| format!("agent-{agent}"));
    if path.file_stem().and_then(|name| name.to_str()) != Some(&expected) {
        return Err(invalid());
    }
    if agent.is_some() {
        let base = main
            .parent()
            .ok_or_else(invalid)?
            .join(session)
            .join("subagents")
            .canonicalize()?;
        if !path.canonicalize()?.starts_with(base) {
            return Err(invalid());
        }
    }
    let key = derived_id(&format!(
        "claude-cursor\0{execution}\0{session}\0{}",
        agent.unwrap_or("")
    ));
    let Some(store) = Store::open(root, false)? else {
        return Ok(());
    };
    let before: Option<Cursor> = store.index("claude-cursor", &key)?;
    drop(store);
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != nix::unistd::getuid().as_raw() {
        return Err(invalid());
    }
    let mut cursor = before
        .clone()
        .filter(|cursor| {
            cursor.device == metadata.dev()
                && cursor.inode == metadata.ino()
                && cursor.offset <= metadata.len()
        })
        .unwrap_or(Cursor {
            owner: Some(execution.to_owned()),
            device: metadata.dev(),
            inode: metadata.ino(),
            ..Cursor::default()
        });
    cursor.owner = Some(execution.to_owned());
    file.seek(SeekFrom::Start(cursor.offset))?;
    let mut bytes = Vec::new();
    file.take(MAX_READ).read_to_end(&mut bytes)?;
    let Some(store) = Store::open(root, false)? else {
        return Ok(());
    };
    if store.index::<Cursor>("claude-cursor", &key)? != before {
        return Ok(());
    }
    let Some(mut owner) = store.read(execution)? else {
        return Ok(());
    };
    if owner.agent != "claude" {
        return Ok(());
    }
    let mut start = 0;
    for end in memchr::memchr_iter(b'\n', &bytes) {
        let line = &bytes[start..end];
        start = end + 1;
        if cursor.skipping {
            cursor.skipping = false;
            continue;
        }
        if line.len() > MAX_LINE {
            owner.dropped_observations = owner.dropped_observations.saturating_add(1);
            continue;
        }
        let Ok(row) = serde_json::from_slice::<Value>(line) else {
            owner.dropped_observations = owner.dropped_observations.saturating_add(1);
            continue;
        };
        project(&store, &owner, session, agent, &row)?;
    }
    // Incomplete asynchronous writes are read again. An overlong line is
    // explicitly lost once and skipped through its eventual newline.
    if bytes.len() as u64 == MAX_READ && bytes.len() - start > MAX_LINE {
        start = bytes.len();
        cursor.skipping = true;
        owner.dropped_observations = owner.dropped_observations.saturating_add(1);
    }
    cursor.offset += start as u64;
    if let Some(agent) = agent {
        parent_from_sidecar(&store, &owner, session, agent, path)?;
    }
    store.write(&owner)?;
    store.write_index("claude-cursor", &key, &cursor)
}

fn project(
    store: &Store,
    owner: &Span,
    session: &str,
    agent: Option<&str>,
    row: &Value,
) -> Result<()> {
    if row["type"] != "assistant" || row["sessionId"].as_str() != Some(session) {
        return Ok(());
    }
    if let (Some(expected), Some(actual)) = (agent, row["agentId"].as_str())
        && expected != actual
    {
        return Ok(());
    }
    let message = &row["message"];
    let Some(native) = model_id(message["id"].as_str()) else {
        return Ok(());
    };
    // API response identity is project-wide: replayed blocks and copied fork
    // history cannot create a second token measurement in another session.
    let id = derived_id(&format!("claude-response\0{}\0{native}", owner.project_id));
    if store
        .read(&id)?
        .is_some_and(|span| span.owner_span_id.as_deref() != Some(&owner.id))
    {
        return Ok(());
    }
    let parent = agent.map_or_else(
        || owner.id.clone(),
        |agent| observation_id(&owner.id, session, "subagent", agent),
    );
    let mut response = child(owner, id.clone(), Some(parent), Kind::Request);
    response.observed_model = model_id(message["model"].as_str());
    let usage = &message["usage"];
    response.tokens = Tokens {
        input: usage["input_tokens"].as_u64(),
        output: usage["output_tokens"].as_u64(),
        cache_read_input: usage["cache_read_input_tokens"].as_u64(),
        cache_write_input: usage["cache_creation_input_tokens"].as_u64(),
        reasoning_output: usage["output_tokens_details"]["thinking_tokens"].as_u64(),
    };
    if response.tokens != Tokens::default() {
        response.token_coverage = Coverage::Partial;
        response.measurement = Some(Measurement {
            source: MeasurementSource::ClaudeMessageUsage,
            granularity: Granularity::Request,
            estimated: false,
            producer: model_id(row["version"].as_str()),
        });
    }
    response.outcome = if message["stop_reason"].is_string() {
        Outcome::Completed
    } else {
        Outcome::Incomplete
    };
    store_event(store, response)?;
    let Some(blocks) = message["content"]
        .as_array()
        .filter(|blocks| blocks.len() <= 1024)
    else {
        return Ok(());
    };
    for block in blocks {
        if block["type"] != "tool_use" {
            continue;
        }
        let (Some(call), Some(name)) = (
            model_id(block["id"].as_str()),
            model_id(block["name"].as_str()),
        ) else {
            continue;
        };
        let tool_id = observation_id(&owner.id, session, "tool", &call);
        let mut tool = child(owner, tool_id.clone(), Some(id.clone()), Kind::Request);
        if name == "Skill" {
            tool.kind = Kind::Skill;
            tool.skill = model_id(block["input"]["skill"].as_str());
        } else if let Some((server, name)) = name
            .strip_prefix("mcp__")
            .and_then(|name| name.split_once("__"))
        {
            tool.kind = Kind::McpTool;
            tool.server = model_id(Some(server));
            tool.tool = model_id(Some(name));
        } else {
            tool.tool = Some(name);
        }
        store_event(store, tool)?;
        if let Some(mut existing) = store.read(&tool_id)?
            && existing.parent_span_id.as_deref() != Some(&id)
        {
            existing.parent_span_id = Some(id.clone());
            store.write(&existing)?;
        }
    }
    Ok(())
}

fn parent_from_sidecar(
    store: &Store,
    owner: &Span,
    session: &str,
    agent: &str,
    path: &Path,
) -> Result<()> {
    // Same exact-file metadata convention exposed by get_subagent_messages.
    // An absent optional sidecar leaves the hook's coarser parent intact.
    let path = path.with_extension("meta.json");
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
    else {
        return Ok(());
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != nix::unistd::getuid().as_raw()
        || metadata.len() > 16 * 1024
    {
        return Ok(());
    }
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 {
        return Ok(());
    }
    let Ok(meta) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(());
    };
    let Some(call) = model_id(meta["toolUseId"].as_str()) else {
        return Ok(());
    };
    let id = observation_id(&owner.id, session, "subagent", agent);
    let mut span = store
        .read(&id)?
        .unwrap_or_else(|| child(owner, id, None, Kind::Subagent));
    span.parent_span_id = Some(observation_id(&owner.id, session, "tool", &call));
    store.write(&span)
}

fn invalid() -> Error {
    Error::new(
        "trace_native_identity",
        "Claude transcript does not match the native session file",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn asynchronous_tail_is_read_once_and_sidecar_links_the_exact_launch() {
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        crate::workspaces::storage::directory(&root).unwrap();
        let owner = Span::session(
            "a".repeat(32),
            "b".repeat(32),
            &"c".repeat(32),
            "claude",
            super::super::Source::Native,
        );
        {
            let store = Store::open(&root, true).unwrap().unwrap();
            store.write(&owner).unwrap();
        }
        let main = temp.path().join("session.jsonl");
        let directory = temp.path().join("session/subagents");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("agent-child.jsonl");
        let row = json!({"type":"assistant","sessionId":"session","agentId":"child","message":{"id":"response-child","model":"claude-observed","usage":{"input_tokens":11,"output_tokens":4},"content":[]}});
        let mut file = std::fs::File::create(&path).unwrap();
        write!(file, "{row}").unwrap();
        capture(&root, &owner.id, "session", Some("child"), &main, &path).unwrap();
        {
            let store = Store::open(&root, false).unwrap().unwrap();
            assert_eq!(store.candidates(None, 10).unwrap().len(), 1);
        }
        writeln!(file).unwrap();
        std::fs::write(
            path.with_extension("meta.json"),
            br#"{"toolUseId":"launch","parentAgentId":null}"#,
        )
        .unwrap();
        capture(&root, &owner.id, "session", Some("child"), &main, &path).unwrap();
        capture(&root, &owner.id, "session", Some("child"), &main, &path).unwrap();
        let store = Store::open(&root, false).unwrap().unwrap();
        let response = store
            .read(&derived_id(&format!(
                "claude-response\0{}\0response-child",
                owner.project_id
            )))
            .unwrap()
            .unwrap();
        assert_eq!(response.tokens.input, Some(11));
        let subagent = store
            .read(&observation_id(&owner.id, "session", "subagent", "child"))
            .unwrap()
            .unwrap();
        assert_eq!(
            subagent.parent_span_id,
            Some(observation_id(&owner.id, "session", "tool", "launch"))
        );
        assert_eq!(store.candidates(None, 10).unwrap().len(), 3);
    }

    #[test]
    fn native_response_ids_deduplicate_blocks_and_keep_usage_and_tool_parentage() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        crate::workspaces::storage::directory(&root).unwrap();
        let store = Store::open(&root, true).unwrap().unwrap();
        let owner = Span::session(
            "a".repeat(32),
            "b".repeat(32),
            &"c".repeat(32),
            "claude",
            super::super::Source::Native,
        );
        store.write(&owner).unwrap();
        let row = json!({"type":"assistant","sessionId":"session","version":"2.1.346","message":{"id":"response-1","model":"claude-observed","usage":{"input_tokens":10,"output_tokens":7,"cache_read_input_tokens":3,"cache_creation_input_tokens":2},"stop_reason":"tool_use","content":[{"type":"tool_use","id":"call-1","name":"mcp__acme__search","input":{"query":"private query"}}]}});
        project(&store, &owner, "session", None, &row).unwrap();
        project(&store, &owner, "session", None, &row).unwrap();
        let id = derived_id(&format!(
            "claude-response\0{}\0response-1",
            owner.project_id
        ));
        let response = store.read(&id).unwrap().unwrap();
        assert_eq!(response.tokens.input, Some(10));
        assert_eq!(response.tokens.output, Some(7));
        assert_eq!(
            response.measurement.unwrap().source,
            MeasurementSource::ClaudeMessageUsage
        );
        let tool = store
            .read(&observation_id(&owner.id, "session", "tool", "call-1"))
            .unwrap()
            .unwrap();
        assert_eq!(tool.parent_span_id.as_deref(), Some(id.as_str()));
        let mut completion = tool.clone();
        completion.outcome = Outcome::Completed;
        completion.elapsed_ms = Some(17);
        store_event(&store, completion).unwrap();
        assert_eq!(store.read(&tool.id).unwrap().unwrap().elapsed_ms, Some(17));
        assert_eq!(store.candidates(None, 10).unwrap().len(), 3);
        assert!(
            !serde_json::to_string(&tool)
                .unwrap()
                .contains("private query")
        );
    }
}
