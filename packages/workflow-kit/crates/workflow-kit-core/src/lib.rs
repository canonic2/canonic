//! Concrete actions and resource limits shared by workflow hosts and script adapters.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::Arc;

/// Capabilities describe what a document requests. Only the host grants them.
#[derive(Clone, Copy, Debug, Ord, PartialOrd, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Run,
    Node,
    Python,
    Shell,
    Mcp,
    Http,
    Browser,
    Device,
    Desktop,
    Terminal,
    Approve,
    Review,
    Snapshot,
    File,
    Fixture,
    Secrets,
    Agent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Node,
    Python,
    Shell,
}

impl Language {
    #[must_use]
    pub fn program(self) -> &'static str {
        match self {
            Self::Node => "node",
            Self::Python => "python3",
            Self::Shell => "sh",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Driver {
    Browser,
    Device,
    Desktop,
    Terminal,
}

/// Script text, prompts and project-relative references are always literal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Inline(String),
    File(String),
}

/// What an author asks for in an agent. The host chooses any omitted harness
/// and model, and refuses a definition it cannot enforce.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Agent {
    pub description: String,
    pub harness: Option<String>,
    pub model: Option<String>,
    /// Every tool the agent may use. An empty list means no tools at all.
    pub tools: Vec<String>,
    /// Host-approved instruction bundles. These convey no tool permission.
    pub skills: Vec<String>,
    pub instructions: String,
}

/// An agent written in the workflow, or a project-relative definition file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentSource {
    Inline(Agent),
    File(String),
}

/// One concrete effect. The host never has to parse expressions or split a shell command.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Run {
        argv: Vec<String>,
        stdin: Option<String>,
        expect_exit: i32,
    },
    Script {
        language: Language,
        source: Source,
        interpreter: String,
        input: Value,
    },
    McpStart {
        argv: Vec<String>,
    },
    Mcp {
        connection: Option<String>,
        tool: String,
        arguments: Value,
    },
    McpRequest {
        method: String,
        params: Value,
    },
    Api {
        protocol: String,
        connection: String,
        operation: String,
        arguments: Value,
    },
    Http {
        connection: String,
        method: String,
        body: Option<Value>,
    },
    Drive {
        driver: Driver,
        operation: String,
        arguments: Value,
    },
    Approve(String),
    Review(String),
    Snapshot {
        name: String,
        value: Value,
    },
    File {
        path: String,
        contents: String,
    },
    /// One question to a fresh agent conversation. The agent receives only
    /// its definition, the prompt and this input.
    Agent {
        /// Shared, since many steps can ask the same agent.
        agent: Arc<AgentSource>,
        prompt: Source,
        input: Value,
    },
}

/// Maximum data budget in bytes for a single workflow value.
pub const MAX_DATA: usize = 16 * 1024 * 1024;

/// Compute the data charge for a JSON value, including container overhead.
///
/// # Errors
/// Rejects values that exceed the size or nesting bounds.
pub fn cost(value: &Value) -> Result<usize, String> {
    let mut left = MAX_DATA;
    charge(&mut left, value, 0)?;
    Ok(MAX_DATA - left)
}

/// Validate the combined budget for a set of named inputs.
///
/// # Errors
/// Rejects fields that exceed the size or nesting bounds.
pub fn check_inputs(fields: &Map<String, Value>) -> Result<(), String> {
    let mut left = MAX_DATA;
    charge_fields(&mut left, fields, 0)
}

fn charge_fields(
    left: &mut usize,
    fields: &Map<String, Value>,
    depth: usize,
) -> Result<(), String> {
    let mut bytes = 32;
    for (key, item) in fields {
        bytes += key.len() + 64;
        charge(left, item, depth + 1)?;
    }
    *left = left.checked_sub(bytes).ok_or("data limit exceeded")?;
    Ok(())
}

fn charge(left: &mut usize, value: &Value, depth: usize) -> Result<(), String> {
    if depth > 64 {
        return Err("data is nested more than 64 levels".into());
    }
    let mut bytes = 32;
    match value {
        Value::String(text) => bytes += text.len(),
        Value::Array(values) => {
            for item in values {
                charge(left, item, depth + 1)?;
            }
        }
        Value::Object(fields) => return charge_fields(left, fields, depth),
        _ => {}
    }
    *left = left.checked_sub(bytes).ok_or("data limit exceeded")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_inputs_count_the_outer_object_in_the_depth_limit() {
        let nested = (0..64).fold(Value::Null, |item, _| Value::Array(vec![item]));
        assert!(cost(&nested).is_ok());
        let inputs = Map::from_iter([("items".to_owned(), nested)]);
        assert!(check_inputs(&inputs).is_err());
        assert!(cost(&Value::Object(inputs)).is_err());
    }
}
