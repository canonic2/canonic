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
use std::sync::Arc;
mod connection;
pub mod discovery;
pub mod events;
pub mod exposure;
pub use connection::{Connection, Protocol, Questions, ToolAttempt, Wire};
pub mod subscription;
mod tools;
pub use tools::{Invocation, Selection, Tools};

pub trait Transport {
    /// # Errors
    /// Return a failure on a transport or JSON-RPC error.
    fn request(&mut self, method: &str, params: Value) -> Result<Value>;

    /// Drain catalog invalidations observed on the same transport.
    fn take_changes(&mut self) -> Changes {
        Changes::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Catalog {
    Tools,
    Prompts,
    Resources,
    Templates,
    Skills,
    Events,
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
            Self::Events => ("events/list", "events", "name"),
        }
    }
}

/// A bounded set of lists invalidated by interleaved notifications.
#[derive(Default)]
pub struct Changes(BTreeSet<Catalog>);

impl Changes {
    pub fn record(&mut self, method: &str) {
        match method {
            "notifications/tools/list_changed" => {
                self.0.insert(Catalog::Tools);
            }
            "notifications/prompts/list_changed" => {
                self.0.insert(Catalog::Prompts);
            }
            events::CHANGED => {
                self.0.insert(Catalog::Events);
            }
            "notifications/resources/list_changed" => {
                self.0
                    .extend([Catalog::Resources, Catalog::Templates, Catalog::Skills]);
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn affects(&self, catalog: Catalog) -> bool {
        self.0.contains(&catalog)
    }
}

type Definitions = BTreeMap<String, Value>;

const HEADER_MISMATCH: &str = "mcp_header_mismatch";

pub struct Client<T> {
    transport: T,
    catalogs: BTreeMap<Catalog, Arc<Definitions>>,
    pending: subscription::Pending,
    observed: Changes,
    paged_tools: bool,
}

fn invalid() -> relay::Error {
    error("mcp_protocol", "Missing, invalid or ambiguous MCP data")
}

fn check_extensions(metadata: &canonic_mcp_kit::Metadata) -> Result<()> {
    if metadata
        .as_map()
        .keys()
        .any(|key| key.starts_with("io.modelcontextprotocol/"))
    {
        return Err(invalid());
    }
    Ok(())
}

fn bounded(value: &Value) -> Result<usize> {
    bounded_by(value, FRAME_BYTES)
}

fn bounded_by(value: &Value, limit: usize) -> Result<usize> {
    let size = serde_json::to_vec(value).map_err(|_| invalid())?.len();
    if size >= limit {
        return Err(error("mcp_capacity", "MCP exchange exceeds the byte limit"));
    }
    Ok(size)
}

fn schema(definition: &Value) -> Result<PreparedSchema> {
    PreparedSchema::new(definition).map_err(|_| invalid())
}

// MCP Kit checks types, reachability and uniqueness of each annotation.
// Its server naming conventions need not apply to the remote operation.
#[must_use]
pub fn valid_headers(schema: &Value) -> bool {
    fn annotated(value: &Value) -> bool {
        match value {
            Value::Object(fields) => {
                fields.contains_key("x-mcp-header") || fields.values().any(annotated)
            }
            Value::Array(items) => items.iter().any(annotated),
            _ => false,
        }
    }
    !annotated(schema)
        || canonic_mcp_kit::Catalog::new(vec![canonic_mcp_kit::Tool::new(
            "request",
            "Request",
            schema.clone(),
        )])
        .is_ok()
}

impl<T: Transport> Client<T> {
    /// Bind one initialized transport. No capability is queried or granted.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            catalogs: BTreeMap::new(),
            pending: subscription::Pending::default(),
            observed: Changes::default(),
            paged_tools: false,
        }
    }

    pub fn into_inner(self) -> T {
        self.transport
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        bounded(&params)?;
        let result = self.exchange(method, params, None)?;
        bounded(&result)?;
        Ok(result)
    }

    fn exchange(&mut self, method: &str, params: Value, listing: Option<Catalog>) -> Result<Value> {
        let result = self.transport.request(method, params);
        if result
            .as_ref()
            .is_err_and(|error| error.code == HEADER_MISMATCH)
        {
            match method {
                "tools/call" => {
                    self.catalogs.remove(&Catalog::Tools);
                }
                "events/poll" | "events/subscribe" | "events/unsubscribe" => {
                    self.catalogs.remove(&Catalog::Events);
                }
                _ => {}
            }
        }
        let changes = self.transport.take_changes();
        let pending = self.pending.take();
        let stale =
            listing.is_some_and(|catalog| changes.affects(catalog) || pending.affects(catalog));
        self.invalidate(changes);
        self.invalidate(pending);
        if stale {
            return Err(invalid());
        }
        result
    }

    /// Follow opaque cursors on this connection. A failed refresh also
    /// retires the previous catalog. Only publish complete snapshots.
    ///
    /// # Errors
    /// Rejects duplicate keys, loops, malformed pages and over-budget results.
    pub fn refresh(&mut self, catalog: Catalog) -> Result<&BTreeMap<String, Value>> {
        self.catalogs.remove(&catalog);
        self.relist(catalog)
    }

    /// Read a complete replacement without discarding an existing list
    /// on a failed read. A change notification still retires that list.
    /// Use only on the same authorized connection and account. Check
    /// transport health and review any new definitions before dispatch.
    ///
    /// # Errors
    /// As for [`Self::refresh`]. Partial pages are never published.
    pub fn relist(&mut self, catalog: Catalog) -> Result<&BTreeMap<String, Value>> {
        self.invalidate(self.pending.take());
        let (method, list, key) = catalog.fields();
        let mut found = BTreeMap::new();
        let mut cursors = BTreeSet::new();
        let mut params = json!({});
        let mut remaining = 16 * FRAME_BYTES;
        let mut entries = 0;
        loop {
            let page = self.exchange(method, params, Some(catalog))?;
            remaining = remaining.checked_sub(bounded(&page)?).ok_or_else(invalid)?;
            for entry in page[list].as_array().ok_or_else(invalid)? {
                entries += 1;
                if entries > 1024 {
                    return Err(invalid());
                }
                if catalog == Catalog::Events && !events::valid(entry) {
                    continue;
                }
                let id = entry[key]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(invalid)?;
                if (catalog == Catalog::Tools && !entry["inputSchema"].is_object())
                    || found.insert(id.into(), entry.clone()).is_some()
                {
                    return Err(invalid());
                }
            }
            if page["nextCursor"].is_null() {
                break;
            }
            let cursor = page["nextCursor"].as_str().ok_or_else(invalid)?;
            let max_cursors = if catalog == Catalog::Events { 99 } else { 64 };
            if cursor.is_empty()
                || cursors.len() >= max_cursors
                || !cursors.insert(cursor.to_owned())
            {
                return Err(invalid());
            }
            params = json!({"cursor":cursor});
            bounded(&params)?;
        }
        if catalog == Catalog::Tools {
            self.paged_tools = !cursors.is_empty();
        }
        self.catalogs.insert(catalog, Arc::new(found));
        self.catalog(catalog).ok_or_else(invalid)
    }

    /// Invalidate snapshots on native list change notifications. A resource
    /// list change also expires resource templates.
    pub fn notify(&mut self, method: &str) {
        let mut changes = Changes::default();
        changes.record(method);
        self.invalidate(changes);
    }

    fn invalidate(&mut self, changes: Changes) {
        for catalog in changes.0 {
            self.catalogs.remove(&catalog);
            self.observed.0.insert(catalog);
        }
    }

    /// Consume the coalesced invalidation for one catalog. Poll when
    /// attaching a listener and after processing inbound messages.
    /// Other catalogs retain their own flags, including derived resource
    /// catalogs. This never dispatches a refresh or restores approval.
    #[must_use]
    pub fn take_change(&mut self, catalog: Catalog) -> bool {
        let changes = self.transport.take_changes();
        self.invalidate(changes);
        self.invalidate(self.pending.take());
        self.observed.0.remove(&catalog)
    }

    #[must_use]
    pub fn catalog(&self, catalog: Catalog) -> Option<&BTreeMap<String, Value>> {
        if self.pending.affects(catalog) {
            return None;
        }
        self.catalogs.get(&catalog).map(AsRef::as_ref)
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

    /// Ask the host only after checking the cached skill and file, then
    /// recheck the manifest with the server before reading. The host verifies
    /// the returned bytes against the reviewed manifest before using them.
    ///
    /// # Errors
    /// Rejects stale manifests, unlisted files, invalid URIs, denials and malformed replies.
    pub fn read_skill_file(
        &mut self,
        snapshot: &Value,
        uri: &str,
        approve: impl FnOnce() -> bool,
    ) -> Result<Value> {
        let skill = snapshot["uri"].as_str().ok_or_else(invalid)?;
        canonic_mcp_kit::resource::validate_uri(uri).map_err(|_| invalid())?;
        let cached = self.lookup(Catalog::Skills, skill)?;
        let files = cached["resources"].as_array().ok_or_else(invalid)?;
        if cached != snapshot || !files.iter().any(|file| file["uri"] == uri) || !approve() {
            return Err(invalid());
        }
        self.skill(skill)?;
        self.contents(uri)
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
    /// This never repeats the call. A modern `mcp_header_mismatch`
    /// invalidates the tool list.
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

/// # Errors
/// Rejects malformed or duplicate argument definitions.
pub fn prompt_arguments(entry: &Value) -> Result<BTreeMap<&str, bool>> {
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
