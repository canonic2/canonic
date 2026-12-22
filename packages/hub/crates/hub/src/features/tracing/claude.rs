//! Bounded reads of the exact native transcript supplied by a Claude hook.
//! The SDK's `SessionMessage` contract preserves API message IDs and usage. No
//! transcript discovery, prompt matching, payload storage or model call occurs.

use super::{
    Coverage, Granularity, Kind, Measurement, MeasurementSource, Span, Tokens, derived_id,
    native_hooks::{child, observation_id, store_event},
    storage::Store,
};
use crate::workspaces::{Error, Result};
use canonic_agent_kit::claude::transcript::{self, CallKind, Cursor};
use serde_json::Value;
use std::path::Path;

pub(super) fn capture(
    root: &Path,
    execution: &str,
    session: &str,
    agent: Option<&str>,
    main: &Path,
    path: &Path,
) -> Result<()> {
    let key = derived_id(&format!(
        "claude-cursor\0{execution}\0{session}\0{}",
        agent.unwrap_or("")
    ));
    let Some(store) = Store::open(root, false)? else {
        return Ok(());
    };
    let before: Option<Cursor> = store.index("claude-cursor", &key)?;
    drop(store);
    let Some(batch) = transcript::read(execution, session, agent, main, path, before.as_ref())
        .map_err(|error| match error {
            transcript::Error::Identity => invalid(),
            transcript::Error::Io(error) => Error::from(error),
        })?
    else {
        return Ok(());
    };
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
    let (cursor, dropped) = batch.visit(|row| project(&store, &owner, session, agent, row))?;
    owner.dropped_observations = owner.dropped_observations.saturating_add(dropped);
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
    let Some(message) = transcript::response(row, session, agent) else {
        return Ok(());
    };
    let native = message.id;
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
    response.observed_model = message.model.map(str::to_owned);
    response.tokens = message.tokens;
    if response.tokens != Tokens::default() {
        response.token_coverage = Coverage::Partial;
        response.measurement = Some(Measurement {
            source: MeasurementSource::ClaudeMessageUsage,
            granularity: Granularity::Request,
            estimated: false,
            producer: message.version.map(str::to_owned),
        });
    }
    response.outcome = message.outcome;
    store_event(store, response)?;
    for call in message.tools {
        let tool_id = observation_id(&owner.id, session, "tool", call.id);
        let mut tool = child(owner, tool_id.clone(), Some(id.clone()), Kind::Request);
        match call.kind {
            CallKind::Skill(skill) => {
                tool.kind = Kind::Skill;
                tool.skill = skill.map(str::to_owned);
            }
            CallKind::Mcp { server, tool: name } => {
                tool.kind = Kind::McpTool;
                tool.server = server.map(str::to_owned);
                tool.tool = name.map(str::to_owned);
            }
            CallKind::Native(name) => tool.tool = Some(name.into()),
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
    let Some(call) = transcript::parent_tool(path)? else {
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
    use super::super::Outcome;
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
