//! Opt-in structured results for direct worker turns. No worker is
//! created and no messages, prompts or tool descriptions are supplied.
use super::definitions::Invalid;
use canonic_mcp_kit::schema::PreparedSchema;
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod request;
pub use request::{Operation, RESPOND, Request, jobs, low_variant};

pub const TOOL: &str = "structured_output";

/// Compile a host-reviewed result schema once for this worker turn.
/// The offline validator rejects unsupported constructs and external
/// references. No schema is fetched on behalf of the caller.
pub struct Output {
    schema: Value,
    wrapped: bool,
    validator: PreparedSchema,
}

impl Output {
    /// Keep an object schema intact. For another root type, keep the
    /// document identity and definitions at the root of the function
    /// parameters and wrap the result in a single required property.
    ///
    /// # Errors
    /// Rejects non-object schema documents and unsupported validation.
    pub fn new(mut schema: Value) -> Result<Self, Invalid> {
        let wrapped = schema["type"] != "object";
        if wrapped {
            let fields = schema.as_object_mut().ok_or(Invalid)?;
            let mut envelope =
                json!({"type":"object","required":["value"],"additionalProperties":false});
            for key in ["$schema", "$id", "$defs", "definitions"] {
                if let Some(value) = fields.remove(key) {
                    envelope[key] = value;
                }
            }
            envelope["properties"] = json!({"value":schema});
            schema = envelope;
        }
        let validator = PreparedSchema::new(&schema).map_err(|_| Invalid)?;
        Ok(Self {
            schema,
            wrapped,
            validator,
        })
    }

    #[must_use]
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    #[must_use]
    pub fn wrapped(&self) -> bool {
        self.wrapped
    }

    /// Review and authorize each turn separately. Offer this tool only
    /// on a direct call from the worker selected by the host.
    #[cfg(feature = "sessions")]
    #[must_use]
    pub fn tool<'a>(&'a self, description: &'a str) -> crate::sessions::inference::Tool<'a> {
        crate::sessions::inference::Tool {
            name: TOOL,
            description,
            schema: &self.schema,
        }
    }

    /// # Errors
    /// Refuses a response outside the schema or validation budget.
    pub fn check<'a>(&self, arguments: &'a Value) -> Result<&'a Value, Invalid> {
        self.validator.validate(arguments).map_err(|_| Invalid)?;
        if self.wrapped {
            arguments.get("value").ok_or(Invalid)
        } else {
            Ok(arguments)
        }
    }

    /// Recover the newest valid result in a complete chronological child
    /// history. Retain the previous turn's assistant ID when reusing a
    /// worker. Validate the binding before reading or disclosing results.
    ///
    /// # Errors
    /// Rejects missing boundaries, ambiguous IDs and malformed assistant rows.
    pub fn recorded<'a>(
        &self,
        child: &str,
        history: &'a [Value],
        after: Option<&str>,
    ) -> Result<Option<&'a Value>, Invalid> {
        child_id(child)?;
        let mut seen = BTreeSet::new();
        let mut found = after.is_none();
        let mut result = None;
        for row in history {
            let id = row["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or(Invalid)?;
            if row["sessionID"] != child || !seen.insert(id) {
                return Err(Invalid);
            }
            if row["type"] != "assistant" {
                continue;
            }
            if Some(id) == after {
                found = true;
                continue;
            }
            if !found {
                continue;
            }
            for part in row["content"].as_array().ok_or(Invalid)? {
                if part["type"] == "tool"
                    && part["name"] == TOOL
                    && part["state"]["status"] == "completed"
                    && let Ok(value) = self.check(&part["state"]["input"])
                {
                    result = Some(value);
                }
            }
        }
        if !found {
            return Err(Invalid);
        }
        Ok(result)
    }
}

pub(super) fn child_id(child: &str) -> Result<(), Invalid> {
    if !child.starts_with("ses") || !super::api::segment(child) {
        return Err(Invalid);
    }
    Ok(())
}

/// A one-shot agent or a reusable worker belonging to one script.
/// Host admission and the parent/child ownership check remain separate.
#[derive(Clone, Copy)]
pub enum Kind<'a> {
    Agent { run: Option<&'a str> },
    Worker { run: Option<&'a str> },
}

/// Create just the worker metadata field. Never import the full parent
/// metadata or permission set without a disclosure decision.
///
/// # Errors
/// Rejects invalid child or script identifiers.
pub fn marker(child: &str, kind: Kind<'_>, output: Option<&Output>) -> Result<Value, Invalid> {
    child_id(child)?;
    let mut entry = json!({"childID":child,"structured":output.is_some()});
    let (name, run) = match kind {
        Kind::Agent { run } => ("agent", run),
        Kind::Worker { run } => ("worker", run),
    };
    entry["kind"] = name.into();
    if let Some(run) = run {
        if run.trim().is_empty() || run.chars().any(char::is_control) {
            return Err(Invalid);
        }
        entry["runID"] = run.into();
    }
    if let Some(output) = output {
        entry["schema"] = output.schema.clone();
        entry["wrapped"] = output.wrapped.into();
    }
    Ok(json!({"codemodeAgent":entry}))
}

/// Inspect the decision before dispatching any effects. Review still
/// requires a host decision on every proposed call.
#[derive(Debug, PartialEq)]
pub enum Disposition<'a> {
    Review,
    NoCalls,
    Blocked,
    Result(&'a Value),
}

/// Permit a direct result at the step limit. A script cannot submit a
/// result on behalf of the worker. No errors contain the proposed value.
///
/// # Errors
/// Rejects malformed result arguments. The host decides whether a new
/// attempt is possible within the remaining step and retry budgets.
pub fn classify<'a>(
    output: Option<&Output>,
    step: super::roles::Step,
    direct: bool,
    name: &str,
    arguments: &'a Value,
) -> Result<Disposition<'a>, Invalid> {
    if name == TOOL {
        return match output {
            Some(schema) if direct => schema.check(arguments).map(Disposition::Result),
            _ => Ok(Disposition::Blocked),
        };
    }
    Ok(if step == super::roles::Step::FinalText {
        Disposition::Blocked
    } else {
        Disposition::Review
    })
}

/// Check the entire response from an admitted direct worker step.
/// A client tool with the same name cannot produce a host result.
/// Never split a mixed batch to accept a result or run a side effect.
///
/// # Errors
/// Rejects a malformed direct result without disclosing its arguments.
#[cfg(feature = "sessions")]
pub fn review<'a>(
    output: Option<&Output>,
    step: super::roles::Step,
    response: &'a crate::sessions::inference::Step,
) -> Result<Disposition<'a>, Invalid> {
    let calls = response.calls();
    if calls.is_empty() {
        return Ok(Disposition::NoCalls);
    }
    if calls.iter().any(|call| !response.host_tool(&call.name))
        || (calls.len() > 1 && calls.iter().any(|call| call.name == TOOL))
    {
        return Ok(Disposition::Blocked);
    }
    classify(output, step, true, &calls[0].name, &calls[0].arguments)
}

/// Replace the marker when a one-shot agent closes. The host still needs to
/// stop its work and reject later prompts. History stays readable.
///
/// # Errors
/// Rejects invalid child identifiers.
pub fn closed(child: &str) -> Result<Value, Invalid> {
    child_id(child)?;
    Ok(json!({"codemodeAgent":{"childID":child,"structured":false,"closed":true}}))
}

/// Close a reusable handle while preserving its worker identity.
/// Result schemas and run-specific fields do not survive closure.
///
/// # Errors
/// Rejects invalid child identifiers.
pub fn closed_worker(child: &str) -> Result<Value, Invalid> {
    let mut metadata = marker(child, Kind::Worker { run: None }, None)?;
    metadata["codemodeAgent"]["closed"] = true.into();
    Ok(metadata)
}
