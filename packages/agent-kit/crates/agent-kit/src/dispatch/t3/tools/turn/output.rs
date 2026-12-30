//! Application-selected T3 output contracts. No prompt changes are made.
use super::{Caller, invalid};
use crate::{
    Error, Result,
    dispatch::{
        runs::{
            Run,
            context::{Context, Filter, Prompt},
            output::Request,
        },
        workflow::shared::{Entries, Shared},
    },
};
use canonic_mcp_kit::{Tool, rpc, schema::PreparedSchema};
use serde_json::{Value, json};

pub const SUBMIT: &str = "t3_submit_output";
const LIMIT: usize = 200_000;

/// Select this only for providers allowed to answer an output request.
#[must_use]
pub fn tool(description: &str) -> Tool {
    super::tool(SUBMIT, description, "json", LIMIT, 0)
}

/// T3 messages without attachments may be provider commands.
#[must_use]
pub fn provider_command(message: &str, attachments: bool) -> bool {
    let text = message.trim();
    !attachments
        && (text.eq_ignore_ascii_case("/compact")
            || text.eq_ignore_ascii_case("/logout")
            || text.split_whitespace().next() == Some("/goal"))
}

fn prepare(schema: &Value) -> Result<PreparedSchema> {
    if !schema.is_object() || schema.to_string().encode_utf16().count() > 32_000 {
        return Err(Error::invalid(
            "Expected an output schema of at most 32,000 UTF-16 units",
        ));
    }
    PreparedSchema::new(schema)
        .map_err(|_| Error::invalid("Unsupported or unguarded recursive output schema"))
}

/// Register the approved contract in the same transaction as its run.
/// Products choose how to describe the contract to the agent.
///
/// # Errors
/// Rejects provider commands, unsupported schemas, unguarded reference
/// cycles and conflicting registrations.
pub fn register(
    db: &Entries<'_>,
    request: &Request,
    schema: &Value,
    message: &str,
    attachments: bool,
) -> Result<()> {
    if provider_command(message, attachments) {
        return Err(Error::invalid("Provider commands cannot request output"));
    }
    prepare(schema)?;
    request.register(db, schema)
}

fn check(schema: &Value, value: &Value) -> Result<()> {
    prepare(schema)?
        .validate_at(value, "result")
        .map_err(|error| {
            // Only point to a declared field. Unknown keys can contain
            // arbitrary submitted data.
            let field = error
                .path
                .strip_prefix("result.")
                .and_then(|p| p.split(['.', '[']).next());
            if let Some(key) = field.filter(|s| {
                s.len() <= 128
                    && !s.contains(char::is_control)
                    && schema["properties"].get(*s).is_some()
            }) {
                Error::invalid(format!("Check the requested schema for result.{key}"))
            } else {
                Error::invalid("Output does not match the requested schema")
            }
        })
}

/// One authoritative snapshot of the caller and surrounding turns.
/// Keep the thread binding and context stable through commit. The
/// host resolves the external run ID from the accepted owner.
pub struct Submission<'a> {
    pub caller: &'a Caller<'a>,
    pub run: Run,
    pub context: &'a Context,
    pub request: &'a Request,
}

impl Submission<'_> {
    /// Validate JSON and commit one result to the reachable owner. Read
    /// prompt metadata and run IDs from the same authorized snapshot.
    /// Neither callback should perform I/O or start a new transaction.
    ///
    /// # Errors
    /// Malformed values, invalid schemas, missing authority, stale runs,
    /// duplicate replies and failed ID resolution leave state unchanged.
    pub fn submit(
        &self,
        store: &mut Shared,
        args: &Value,
        prompts: impl FnOnce(&[Filter]) -> Result<Vec<Prompt>>,
        run_id: impl FnOnce(&Entries<'_>, Run) -> Result<String>,
    ) -> Result<Value> {
        self.caller.check()?;
        let raw = args["json"].as_str().ok_or_else(invalid)?;
        if !rpc::only(args, &["json"]) || raw.encode_utf16().count() > LIMIT {
            return Err(invalid());
        }
        let value =
            serde_json::from_str(raw).map_err(|_| Error::invalid("Expected valid JSON text"))?;
        store.transaction(|db| {
            let owner =
                self.request
                    .submit_from(db, self.context, self.run, prompts, value, check)?;
            let id = run_id(db, owner)?;
            if !super::valid(&id) {
                return Err(invalid());
            }
            Ok(json!({"runId":id}))
        })
    }
}
