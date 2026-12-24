//! MCP client primitives for one host-selected, initialized connection.
//! The application binds the principal and server. Use `Connection` for
//! protocol negotiation and reply correlation or supply an initialized
//! `Transport` directly. Never replay a write.
use crate::relay::{self, FRAME_BYTES, Result, error};
use canonic_mcp_kit::completion::CompleteResult;
pub use canonic_mcp_kit::completion::{CompletionArgument, CompletionReference};
use canonic_mcp_kit::schema::PreparedSchema;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
mod connection;
pub use connection::{Connection, Protocol, Wire};
#[cfg(feature = "sessions")]
mod tools;
#[cfg(feature = "sessions")]
pub use tools::{Selection, Tools};

pub trait Transport {
    /// # Errors
    /// Return a failure on a transport or JSON-RPC error.
    fn request(&mut self, method: &str, params: Value) -> Result<Value>;
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Catalog {
    Tools,
    Prompts,
    Resources,
    Templates,
    Skills,
}

impl Catalog {
    fn fields(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Tools => ("tools/list", "tools", "name"),
            Self::Prompts => ("prompts/list", "prompts", "name"),
            Self::Resources => ("resources/list", "resources", "uri"),
            Self::Templates => (
                "resources/templates/list",
                "resourceTemplates",
                "uriTemplate",
            ),
            Self::Skills => ("skills/list", "skills", "uri"),
        }
    }
}

type Definitions = BTreeMap<String, Value>;

pub struct Client<T> {
    transport: T,
    catalogs: BTreeMap<Catalog, Definitions>,
}

fn invalid() -> relay::Error {
    error("mcp_protocol", "Missing, invalid or ambiguous MCP data")
}

fn bounded(value: &Value) -> Result<usize> {
    let size = serde_json::to_vec(value).map_err(|_| invalid())?.len();
    if size >= FRAME_BYTES {
        return Err(error("mcp_capacity", "MCP exchange exceeds the byte limit"));
    }
    Ok(size)
}

fn schema(definition: &Value) -> Result<PreparedSchema> {
    PreparedSchema::new(definition).map_err(|_| invalid())
}

impl<T: Transport> Client<T> {
    /// Bind one initialized transport. No capability is queried or granted.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            catalogs: BTreeMap::new(),
        }
    }

    pub fn into_inner(self) -> T {
        self.transport
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        bounded(&params)?;
        let result = self.transport.request(method, params)?;
        bounded(&result)?;
        Ok(result)
    }

    /// Follow opaque cursors on this connection. A failed refresh also
    /// retires the previous catalog. Only publish complete snapshots.
    ///
    /// # Errors
    /// Rejects duplicate keys, loops, malformed pages and over-budget results.
    pub fn refresh(&mut self, catalog: Catalog) -> Result<&BTreeMap<String, Value>> {
        self.catalogs.remove(&catalog);
        let (method, list, key) = catalog.fields();
        let mut found = BTreeMap::new();
        let mut cursors = BTreeSet::new();
        let mut params = json!({});
        let mut remaining = 16 * FRAME_BYTES;
        loop {
            let page = self.transport.request(method, params)?;
            remaining = remaining.checked_sub(bounded(&page)?).ok_or_else(invalid)?;
            for entry in page[list].as_array().ok_or_else(invalid)? {
                let id = entry[key]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(invalid)?;
                if (catalog == Catalog::Tools && !entry["inputSchema"].is_object())
                    || found.len() >= 1024
                    || found.insert(id.into(), entry.clone()).is_some()
                {
                    return Err(invalid());
                }
            }
            if page["nextCursor"].is_null() {
                break;
            }
            let cursor = page["nextCursor"].as_str().ok_or_else(invalid)?;
            if cursor.is_empty() || cursors.len() >= 64 || !cursors.insert(cursor.to_owned()) {
                return Err(invalid());
            }
            params = json!({"cursor":cursor});
            bounded(&params)?;
        }
        Ok(self.catalogs.entry(catalog).or_insert(found))
    }

    /// Invalidate snapshots on native list change notifications. A resource
    /// list change also expires resource templates.
    pub fn notify(&mut self, method: &str) {
        match method {
            "notifications/tools/list_changed" => {
                self.catalogs.remove(&Catalog::Tools);
            }
            "notifications/prompts/list_changed" => {
                self.catalogs.remove(&Catalog::Prompts);
            }
            "notifications/resources/list_changed" => {
                self.catalogs.remove(&Catalog::Resources);
                self.catalogs.remove(&Catalog::Templates);
                self.catalogs.remove(&Catalog::Skills);
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn catalog(&self, catalog: Catalog) -> Option<&BTreeMap<String, Value>> {
        self.catalogs.get(&catalog)
    }

    fn lookup(&self, catalog: Catalog, key: &str) -> Result<&Value> {
        self.catalog(catalog)
            .and_then(|entries| entries.get(key))
            .ok_or_else(invalid)
    }

    /// Request suggestions for a listed prompt or URI template. Use only on
    /// a connection that advertised completions. The host decides what to
    /// disclose as partial values and resolved context.
    ///
    /// # Errors
    /// Refuses unknown targets, malformed or inconsistent suggestions and
    /// results outside the completion budgets.
    pub fn complete(
        &mut self,
        target: &CompletionReference,
        argument: &CompletionArgument,
        context: &BTreeMap<String, String>,
    ) -> Result<Value> {
        match target {
            CompletionReference::Prompt { name, .. } => {
                let entry = self.lookup(Catalog::Prompts, name)?;
                let names = prompt_arguments(entry)?;
                if !names.contains_key(argument.name.as_str())
                    || context.keys().any(|k| !names.contains_key(k.as_str()))
                {
                    return Err(invalid());
                }
            }
            CompletionReference::Resource { uri } => {
                self.lookup(Catalog::Templates, uri)?;
            }
        }
        let mut params = json!({"ref":target,"argument":argument});
        if !context.is_empty() {
            params["context"] = json!({"arguments":context});
        }
        let mut result = self.request("completion/complete", params)?;
        let completion = &result["completion"];
        let values = serde_json::from_value(completion["values"].clone()).map_err(|_| invalid())?;
        let total = completion
            .get("total")
            .map(|v| v.as_u64().ok_or_else(invalid))
            .transpose()?;
        let more = completion
            .get("hasMore")
            .map(|v| v.as_bool().ok_or_else(invalid))
            .transpose()?;
        CompleteResult::new(values, total, more).map_err(|_| invalid())?;
        Ok(result["completion"].take())
    }

    /// Get a reviewed prompt without automatically adding it to any session.
    ///
    /// # Errors
    /// Rejects missing required arguments, unknown prompts and invalid replies.
    pub fn prompt(&mut self, name: &str, args: &BTreeMap<String, String>) -> Result<Value> {
        let entry = self.lookup(Catalog::Prompts, name)?;
        let names = prompt_arguments(entry)?;
        if names
            .iter()
            .any(|(key, required)| *required && !args.contains_key(*key))
            || args.keys().any(|key| !names.contains_key(key.as_str()))
        {
            return Err(invalid());
        }
        let result = self.request("prompts/get", json!({"name":name,"arguments":args}))?;
        if !result["messages"].is_array() {
            return Err(invalid());
        }
        Ok(result)
    }

    /// Read a listed, host-authorized resource. The host controls access to
    /// the requested URI and the disclosure of every returned content item.
    ///
    /// # Errors
    /// Refuses unlisted URIs and unexpected envelopes.
    pub fn read(&mut self, uri: &str) -> Result<Value> {
        self.lookup(Catalog::Resources, uri)?;
        self.contents(uri)
    }

    /// Resolve a listed template using the host's URI implementation and
    /// authorization policy. Check the expanded URI before returning it.
    ///
    /// # Errors
    /// Rejects stale templates, host refusals, invalid URIs or malformed results.
    pub fn read_template(
        &mut self,
        template: &str,
        resolve: impl FnOnce(&Value) -> Result<String>,
    ) -> Result<Value> {
        let uri = resolve(self.lookup(Catalog::Templates, template)?)?;
        canonic_mcp_kit::resource::validate_uri(&uri).map_err(|_| invalid())?;
        self.contents(&uri)
    }

    fn contents(&mut self, uri: &str) -> Result<Value> {
        let result = self.request("resources/read", json!({"uri":uri}))?;
        if !result["contents"].is_array() {
            return Err(invalid());
        }
        Ok(result)
    }

    /// Recheck a reviewed skill manifest. The host decides which files to
    /// read and verifies their integrity before any use.
    ///
    /// # Errors
    /// Refuses unlisted skills. Discards the catalog on a changed manifest.
    pub fn skill(&mut self, uri: &str) -> Result<&Value> {
        self.lookup(Catalog::Skills, uri)?;
        let response = self.request("skills/get", json!({"uri":uri}))?;
        if &response["skill"] != self.lookup(Catalog::Skills, uri)? {
            self.catalogs.remove(&Catalog::Skills);
            return Err(invalid());
        }
        self.lookup(Catalog::Skills, uri)
    }

    /// Invoke a host-approved tool. Validate the advertised schemas offline
    /// before execution and before returning successful structured results.
    /// A tool-reported error is content for the host to inspect.
    ///
    /// # Errors
    /// Refuses unknown tools, failed validation, invalid replies and transport errors.
    pub fn call(&mut self, name: &str, args: Value) -> Result<Value> {
        let contract = Contract::prepare(self.lookup(Catalog::Tools, name)?)?;
        let params = contract.prepare_call(name, args)?;
        self.invoke(params, &contract)
    }

    fn invoke(&mut self, params: Value, contract: &Contract) -> Result<Value> {
        let result = self.request("tools/call", params)?;
        if result.get("isError").is_some_and(|e| !e.is_boolean()) || !result["content"].is_array() {
            return Err(invalid());
        }
        if result["isError"] != true
            && let Some(output) = &contract.output
        {
            let data = result.get("structuredContent").ok_or_else(invalid)?;
            output.validate(data).map_err(|_| invalid())?;
        }
        Ok(result)
    }
}

fn prompt_arguments(entry: &Value) -> Result<BTreeMap<&str, bool>> {
    let mut names = BTreeMap::new();
    if let Some(arguments) = entry.get("arguments") {
        for arg in arguments.as_array().ok_or_else(invalid)? {
            let key = arg["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            let required = arg
                .get("required")
                .map(|value| value.as_bool().ok_or_else(invalid))
                .transpose()?
                .unwrap_or(false);
            if names.insert(key, required).is_some() {
                return Err(invalid());
            }
        }
    }
    Ok(names)
}

struct Contract {
    input: PreparedSchema,
    output: Option<PreparedSchema>,
}

impl Contract {
    fn prepare(definition: &Value) -> Result<Self> {
        Ok(Self {
            input: schema(&definition["inputSchema"])?,
            output: definition.get("outputSchema").map(schema).transpose()?,
        })
    }
    fn prepare_call(&self, name: &str, args: Value) -> Result<Value> {
        if !args.is_object() {
            return Err(invalid());
        }
        self.input.validate(&args).map_err(|_| invalid())?;
        let mut params = json!({"name":name});
        params["arguments"] = args;
        bounded(&params)?;
        Ok(params)
    }
}
