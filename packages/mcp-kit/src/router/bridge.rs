//! Explicit adapters for hosts that only know how to call tools.

use super::{Route, failure, structured};
use crate::{
    Content, GetPromptResult, Prompt, PromptCall, PromptCatalog, PromptError, ReadResourceResult,
    Resource, ResourceCatalog, ResourceError, Tool, ToolResult,
    http::Operation,
    stdio::{Context, Outcome},
};
use serde_json::json;

impl Route {
    /// Exposes one prompt with a closed string argument schema. The access
    /// callback receives a validated `prompts/get` operation before rendering.
    /// Reuse the same access rule as for native prompt requests. The result
    /// preserves message roles in structured data and in a JSON text block.
    ///
    /// # Errors
    /// Returns [`PromptError`] for an invalid declaration.
    pub fn prompt(
        name: impl Into<String>,
        prompt: Prompt,
        allow: impl Fn(&Operation<'_>, &Context) -> bool + Send + Sync + 'static,
        render: impl Fn(PromptCall, &Context) -> Result<GetPromptResult, String> + Send + Sync + 'static,
    ) -> Result<Self, PromptError> {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for arg in &prompt.arguments {
            let mut property =
                json!({"type":"string","maxLength":crate::prompt::MAX_ARGUMENT_BYTES});
            if let Some(description) = &arg.description {
                property["description"] = json!(description);
            }
            properties.insert(arg.name.clone(), property);
            if arg.required {
                required.push(arg.name.clone());
            }
        }
        let target = prompt.name.clone();
        let tool = Tool::new(
            name,
            prompt
                .description
                .clone()
                .unwrap_or_else(|| format!("Render {target}.")),
            json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        );
        let catalog = PromptCatalog::new(vec![prompt])?;
        Ok(Self::new(tool, move |call, context| {
            let mut params = json!({"name":target});
            params["arguments"] = call.arguments;
            if let Some(token) = call.progress_token {
                params["_meta"] = json!({"progressToken":token});
            }
            let request = match catalog.call(&params) {
                Ok(request) => request,
                Err(error) => return failure(error.message),
            };
            let operation = Operation {
                method: "prompts/get",
                name: Some(&target),
                params: &params,
            };
            if !allow(&operation, context) {
                return failure("Prompt unavailable.");
            }
            match render(request, context) {
                Ok(result) => structured(&result, context),
                Err(message) => failure(message),
            }
        }))
    }

    /// Exposes a fixed, application-owned resource with no caller-supplied URI.
    /// Reuse the native read policy in `allow`. The reader supplies bounded
    /// contents, which the tool returns as embedded resource blocks.
    ///
    /// # Errors
    /// Refuses invalid resources and Apps documents, which have their own
    /// capability checks and read path.
    pub fn resource(
        name: impl Into<String>,
        resource: Resource,
        allow: impl Fn(&Operation<'_>, &Context) -> bool + Send + Sync + 'static,
        read: impl Fn(&str, &Context) -> Result<ReadResourceResult, String> + Send + Sync + 'static,
    ) -> Result<Self, ResourceError> {
        if crate::apps::is_ui(&resource.uri) {
            return Err(ResourceError::Field("ui resource"));
        }
        let uri = resource.uri.clone();
        let tool = Tool::new(
            name,
            resource
                .description
                .clone()
                .unwrap_or_else(|| format!("Read {}.", resource.name)),
            json!({"type":"object","additionalProperties":false}),
        );
        ResourceCatalog::new(vec![resource], vec![])?;
        let params = json!({"uri":uri});
        Ok(Self::new(tool, move |_, context| {
            let operation = Operation {
                method: "resources/read",
                name: Some(&uri),
                params: &params,
            };
            if !allow(&operation, context) {
                return failure("Resource unavailable.");
            }
            match read(&uri, context) {
                Ok(result) => Outcome::Tool(ToolResult::success(
                    result.contents.into_iter().map(Content::resource).collect(),
                )),
                Err(message) => failure(message),
            }
        }))
    }
}
