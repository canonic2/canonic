use super::{Invalid, Output, child_id};
use crate::opencode::roles::Model;
use serde_json::{Value, json};

/// A request belongs to one script. A handle is never a grant to use
/// the named session. Match it against the current script's open set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Agent,
    Start,
    Ask,
    Jobs,
    Stop,
    Close,
    Llm,
}

/// Validated script inputs, prior to application policy, resolving a
/// model or role, or electing to disclose any history or instruction.
pub struct Request {
    pub operation: Operation,
    pub child: Option<String>,
    pub prompt: Option<String>,
    pub agent: Option<String>,
    pub label: Option<String>,
    pub system: Option<String>,
    pub retries: u8,
    pub output: Option<Output>,
    model: Option<Value>,
}

fn string(input: &Value, key: &str) -> Result<Option<String>, Invalid> {
    input
        .get(key)
        .map(|value| value.as_str().map(str::to_owned).ok_or(Invalid))
        .transpose()
}

impl Request {
    /// Parse one script call. Options must be supplied as an object,
    /// including an empty one for a call without options.
    ///
    /// # Errors
    /// Rejects fields for a different operation, empty prompts, invalid
    /// schemas, invalid model references and retry counts above three.
    pub fn parse(
        operation: Operation,
        child: Option<&str>,
        prompt: Option<&str>,
        options: &Value,
    ) -> Result<Self, Invalid> {
        let input = matches!(
            operation,
            Operation::Agent | Operation::Ask | Operation::Llm
        );
        let start = matches!(operation, Operation::Start | Operation::Agent);
        let llm = operation == Operation::Llm;
        let needs_handle = matches!(
            operation,
            Operation::Ask | Operation::Jobs | Operation::Stop | Operation::Close
        );
        if input != prompt.is_some()
            || prompt.is_some_and(|s| s.trim().is_empty())
            || child.is_some() != needs_handle
        {
            return Err(Invalid);
        }
        if let Some(id) = child {
            child_id(id)?;
        }
        for key in options.as_object().ok_or(Invalid)?.keys() {
            let allowed = match key.as_str() {
                "schema" | "retries" => input,
                "agent" => start,
                "model" | "label" => start || llm,
                "system" => llm,
                _ => false,
            };
            if !allowed {
                return Err(Invalid);
            }
        }
        let retries = options
            .get("retries")
            .map(|v| {
                v.as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .filter(|n| *n <= 3)
                    .ok_or(Invalid)
            })
            .transpose()?
            .unwrap_or(0);
        let model = string(options, "model")?.map(Value::String);
        if let Some(name) = &model {
            Model::parse(name)?;
        }
        Ok(Self {
            operation,
            child: child.map(str::to_owned),
            prompt: prompt.map(str::to_owned),
            agent: string(options, "agent")?,
            system: string(options, "system")?,
            label: string(options, "label")?,
            retries,
            output: options
                .get("schema")
                .cloned()
                .map(Output::new)
                .transpose()?,
            model,
        })
    }

    #[must_use]
    pub fn model(&self) -> Option<Model<'_>> {
        self.model.as_ref().and_then(|v| Model::parse(v).ok())
    }
}

/// Optional low-effort selection for a stateless call. Keep an explicit
/// variant, even if it is outside the suggestions. The host must check
/// availability before routing.
#[must_use]
pub fn low_variant<'a>(explicit: Option<&'a str>, available: &[&str]) -> Option<&'a str> {
    explicit.or_else(|| {
        ["low", "minimal", "none"]
            .into_iter()
            .find(|s| available.contains(s))
    })
}

/// Select only running shell and Code Mode jobs owned by this worker.
/// Supply the fallback script title. The host reviews command disclosure.
///
/// # Errors
/// Rejects invalid identifiers and malformed selected jobs.
pub fn jobs(child: &str, rows: &[Value], script_title: &str) -> Result<Vec<Value>, Invalid> {
    child_id(child)?;
    let mut selected = Vec::new();
    for row in rows {
        if row["sessionID"] != child || row["status"] != "running" {
            continue;
        }
        let mut entry = match row["kind"].as_str() {
            Some("shell") => {
                let command = row["command"].as_str().ok_or(Invalid)?;
                json!({"kind":"shell","command":command,"title":row["title"].as_str().unwrap_or(command)})
            }
            Some("codemode") => {
                json!({"kind":"codemode","title":row["title"].as_str().unwrap_or(script_title)})
            }
            _ => continue,
        };
        entry["id"] = row["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(Invalid)?
            .into();
        entry["status"] = "running".into();
        entry["startedAt"] = row["time"]["started"].as_u64().ok_or(Invalid)?.into();
        selected.push(entry);
    }
    Ok(selected)
}

/// The dedicated result function for a stateless generation.
pub const RESPOND: &str = "respond";

#[cfg(feature = "sessions")]
impl Request {
    /// Prepare a stateless call to an approved model. The caller reviews
    /// the proposed system text and supplies any reminder and description.
    /// Do not add history or ordinary session tools.
    ///
    /// # Errors
    /// Refuses other operations, missing prompts and invalid requests.
    pub fn stateless(
        &self,
        format: crate::sessions::inference::Format,
        model: &str,
        limit: u32,
        description: &str,
        prompt_override: Option<&str>,
    ) -> Result<crate::sessions::inference::Request, Invalid> {
        use crate::sessions::inference::{Request as Generation, Tool};
        if self.operation != Operation::Llm {
            return Err(Invalid);
        }
        let function = self.output.as_ref().map(|schema| Tool {
            name: RESPOND,
            description,
            schema: schema.schema(),
        });
        let prompt = prompt_override.or(self.prompt.as_deref()).ok_or(Invalid)?;
        Generation::new(
            format,
            model,
            self.system.as_deref(),
            prompt,
            limit,
            function.as_slice(),
        )
        .map_err(|_| Invalid)
    }

    /// Extract the text or raw output arguments for the script backend.
    /// Validate arguments with the request's output before disclosure.
    ///
    /// # Errors
    /// Rejects other operations and unexpected or missing result calls.
    pub fn generated(&self, reply: &crate::sessions::inference::Step) -> Result<Value, Invalid> {
        if self.operation != Operation::Llm {
            return Err(Invalid);
        }
        match (self.output.is_some(), reply.calls()) {
            (false, []) => Ok(Value::String(reply.text.clone())),
            (true, [call]) if call.name == RESPOND && reply.host_tool(RESPOND) => {
                Ok(call.arguments.clone())
            }
            _ => Err(Invalid),
        }
    }
}
