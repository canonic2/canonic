//! Bind tools to handlers, then prepare a single catalog for a driver.
//!
//! Pass the router and its own [catalog](ToolRouter::catalog) to the driver.
//! The session checks the public arguments before dispatch, and the driver
//! checks the result against the contract captured at admission.

use crate::{
    Annotations, Catalog, CatalogError, Client, Content, RpcError, ServerInfo, Tool, ToolApproval,
    ToolCall, ToolResult, rpc,
    stdio::{Context, Handler, Outcome, Request},
};
use std::{collections::HashMap, sync::Arc};

mod arguments;
mod bridge;
#[cfg(feature = "typed-tools")]
mod services;
pub use arguments::Argument;
#[cfg(feature = "typed-tools")]
pub use services::{ServiceError, Services};

type Callback = Box<dyn Fn(ToolCall, &Context) -> Outcome + Send + Sync>;

/// Publishes a group under `prefix.local_name`. Combine the resulting routes
/// with other groups in order. The callback receives the published name.
///
/// # Errors
/// Returns [`CatalogError::InvalidName`] for an invalid prefix or local name.
/// [`ToolRouter::new`] checks final names and collisions across groups.
pub fn namespace(
    prefix: &str,
    routes: impl IntoIterator<Item = Route>,
) -> Result<Vec<Route>, CatalogError> {
    if !crate::tool::valid_name(prefix) {
        return Err(CatalogError::InvalidName(prefix.into()));
    }
    routes
        .into_iter()
        .map(|mut route| {
            if !crate::tool::valid_name(&route.tool.name) {
                return Err(CatalogError::InvalidName(route.tool.name));
            }
            route.tool.name = format!("{prefix}.{}", route.tool.name);
            Ok(route)
        })
        .collect()
}

/// One tool and the operation implementing it. Only the declared arguments
/// are supplied by the client.
#[must_use]
pub struct Route {
    tool: Tool,
    invoke: Callback,
}

impl Route {
    /// Registers a declared tool with access to every driver outcome.
    pub fn new(
        tool: Tool,
        invoke: impl Fn(ToolCall, &Context) -> Outcome + Send + Sync + 'static,
    ) -> Self {
        Self {
            tool,
            invoke: Box::new(invoke),
        }
    }

    /// Derives an input object schema for deserialization and a result schema
    /// for serialization. Both pass through ordinary catalog preparation.
    ///
    /// Use a struct with `#[serde(deny_unknown_fields)]` to refuse extra keys.
    /// Return an error string only if it is safe to show the caller. A success
    /// supplies both structured content and its JSON text representation.
    #[cfg(feature = "typed-tools")]
    pub fn typed<I, O>(
        name: impl Into<String>,
        description: impl Into<String>,
        invoke: impl Fn(I, &Context) -> Result<O, String> + Send + Sync + 'static,
    ) -> Self
    where
        I: serde::de::DeserializeOwned + schemars::JsonSchema,
        O: serde::Serialize + schemars::JsonSchema,
    {
        use schemars::generate::SchemaSettings;

        let input = SchemaSettings::draft2020_12()
            .for_deserialize()
            .into_generator()
            .into_root_schema_for::<I>();
        let mut output = SchemaSettings::draft2020_12()
            .for_serialize()
            .into_generator()
            .into_root_schema_for::<O>();
        output.ensure_object();
        let tool =
            Tool::new(name, description, input.to_value()).with_output_schema(output.to_value());
        Self::new(tool, move |call, context| {
            let Ok(input) = serde_json::from_value(call.arguments) else {
                return failure("Cannot decode arguments. Check field types and ranges.");
            };
            let result = match invoke(input, context) {
                Ok(value) => value,
                Err(message) => return failure(message),
            };
            structured(&result, context)
        })
    }

    /// Sets the approval policy on the registered tool.
    pub fn with_approval(mut self, approval: ToolApproval) -> Self {
        self.tool.approval = approval;
        self
    }

    /// Sets behavior hints, including the read-only scheduling hint.
    pub fn with_annotations(mut self, annotations: Annotations) -> Self {
        self.tool.annotations = annotations;
        self
    }

    /// Attaches Apps metadata, including optional app-only visibility.
    pub fn with_ui(mut self, ui: crate::ToolUi) -> Self {
        self.tool.ui = Some(ui);
        self
    }
}

fn structured(result: &impl serde::Serialize, context: &Context) -> Outcome {
    use crate::{json, schema::MAX_VALUE_BYTES};
    let encoded = json::encode_checked(result, MAX_VALUE_BYTES, &|| context.check());
    let Some(value) = encoded
        .ok()
        .and_then(|bytes| json::parse(&bytes, MAX_VALUE_BYTES).ok())
    else {
        return failure("Cannot encode the tool output within the JSON limits.");
    };
    Outcome::Tool(ToolResult::structured(value, false))
}

fn failure(message: impl Into<String>) -> Outcome {
    Outcome::Tool(ToolResult::error(vec![Content::text(message)]))
}

/// A tools-only handler. A server with its own initialization, admission
/// or other methods can delegate just its tool requests to [`Handler::call`].
pub struct ToolRouter {
    info: ServerInfo,
    catalog: Arc<Catalog>,
    callbacks: HashMap<String, Callback>,
}

impl ToolRouter {
    /// Freezes the declarations and their dispatch table in publication order.
    ///
    /// # Errors
    /// Returns the first [`CatalogError`], including a duplicate across groups.
    pub fn new(
        info: ServerInfo,
        routes: impl IntoIterator<Item = Route>,
    ) -> Result<Self, CatalogError> {
        let (tools, callbacks) = routes
            .into_iter()
            .map(|route| {
                let name = route.tool.name.clone();
                (route.tool, (name, route.invoke))
            })
            .unzip();
        Ok(Self {
            info,
            catalog: Arc::new(Catalog::new(tools)?),
            callbacks,
        })
    }

    /// The matching catalog to pass to the driver.
    #[must_use]
    pub fn catalog(&self) -> Arc<Catalog> {
        Arc::clone(&self.catalog)
    }
}

impl Handler for ToolRouter {
    fn initialize(&self, _: &Client) -> Result<ServerInfo, RpcError> {
        Ok(self.info.clone())
    }

    fn call(&self, request: Request, context: &Context) -> Outcome {
        let Request::Tool(call) = request else {
            return Outcome::Method(Err(RpcError::new(
                rpc::METHOD_NOT_FOUND,
                "Method not found",
            )));
        };
        let Some(invoke) = self.callbacks.get(&call.name) else {
            return failure("No operation registered for this tool.");
        };
        invoke(call, context)
    }
}
