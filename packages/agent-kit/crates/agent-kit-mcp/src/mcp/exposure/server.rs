use super::{Audience, CALL, Exposure, Mode, Provider, SEARCH, helper, search, target};
use canonic_mcp_kit::{
    Content, Inbound, RpcError, ServerInfo, Session, ToolResult, http::Grant, modern, rpc,
};
use serde_json::{Value, json};

fn invalid(message: &'static str) -> RpcError {
    RpcError::new(rpc::INVALID_PARAMS, message)
}

fn reject(session: &mut Session, id: Value, error: &RpcError) -> Inbound {
    session.finish(&id);
    Inbound::Reply(rpc::failure(id, error))
}

fn complete(session: &mut Session, id: Value, result: &ToolResult) -> Inbound {
    let context = session.request_context(&id);
    session.finish(&id);
    let Some(context) = context else {
        return Inbound::Reply(rpc::success(id, json!(result)));
    };
    let reply = context
        .encode_success(
            &id,
            result,
            canonic_mcp_kit::DEFAULT_MAX_MESSAGE_BYTES,
            &|| Ok(()),
        )
        .ok()
        .and_then(|encoded| serde_json::from_slice(&encoded).ok())
        .unwrap_or_else(|| {
            rpc::failure(
                id,
                &RpcError::new(rpc::INTERNAL_ERROR, "Cannot encode tool result"),
            )
        });
    Inbound::Reply(reply)
}

impl Audience<'_> {
    /// Complete a legacy handshake and advertise list changes to providers
    /// that load search results dynamically.
    #[must_use]
    pub fn accept_initialize(self, session: &mut Session, id: Value, info: &ServerInfo) -> Value {
        let mut reply = session.accept_initialize(id, info);
        if self.0.is_some_and(|client| client.mode == Mode::Dynamic)
            && let Some(flag) = reply.pointer_mut("/result/capabilities/tools/listChanged")
        {
            *flag = Value::Bool(true);
        }
        reply
    }
}

impl Exposure {
    /// Process one MCP frame using the application's authenticated audience
    /// and verified grant. Send the optional notification before the event's
    /// reply. Forward other events as usual, including target authorization,
    /// approval, execution and finishing the outstanding call. Verify bearer
    /// scope and expiry at the transport boundary for every request.
    #[must_use]
    pub fn receive(
        &mut self,
        session: &mut Session,
        audience: Audience<'_>,
        grant: Option<&Grant>,
        frame: Value,
    ) -> (Option<Value>, Inbound) {
        let listing = frame["method"] == "tools/list";
        let proxy = (frame["method"] == "tools/call" && frame["params"]["name"] == CALL)
            .then(|| frame.clone());
        let event = session.receive_with_grant(frame, grant);
        match event {
            Inbound::Reply(mut reply) if listing => {
                if let Some(entries) = reply
                    .pointer_mut("/result/tools")
                    .and_then(Value::as_array_mut)
                {
                    entries.retain(|row| {
                        row["name"]
                            .as_str()
                            .is_some_and(|name| self.listed(audience, name))
                    });
                    if let Some(result) = reply["result"].as_object_mut() {
                        result.remove("ttlMs");
                        result.remove("cacheScope");
                    }
                }
                (None, Inbound::Reply(reply))
            }
            Inbound::InvalidArguments { id, call, .. } if helper(&call.name) => (
                None,
                reject(session, id, &invalid("Invalid discovery arguments")),
            ),
            Inbound::Tool { id, call } if helper(&call.name) => {
                let Some(provider) = audience.0 else {
                    return (
                        None,
                        reject(session, id, &invalid("Active provider session required")),
                    );
                };
                if call.name == SEARCH {
                    return self.search(session, provider, grant, id, &call.arguments);
                }
                let Some(frame) = proxy else {
                    return (None, reject(session, id, &invalid("Expected tool call")));
                };
                (
                    None,
                    invoke(session, grant, id, frame, call.arguments, provider.metadata),
                )
            }
            other => (None, other),
        }
    }

    fn search(
        &mut self,
        session: &mut Session,
        provider: Provider<'_>,
        grant: Option<&Grant>,
        id: Value,
        args: &Value,
    ) -> (Option<Value>, Inbound) {
        let Some(query) = args["query"]
            .as_str()
            .filter(|s| s.encode_utf16().count() <= 500)
        else {
            return (None, reject(session, id, &invalid("Invalid search query")));
        };
        let version = if session.request_context(&id).is_some() {
            modern::PROTOCOL_VERSION
        } else {
            session.client().map_or("", |c| &c.protocol_version)
        };
        let result = {
            let catalog = session.catalog();
            let Ok(view) = catalog.view(version, session.supports_apps(Some(&id)), grant) else {
                return (None, reject(session, id, &invalid("Unknown tool view")));
            };
            let visible = catalog
                .tools()
                .iter()
                .filter_map(|tool| view.get(&tool.name));
            search::find(visible, query, provider.mode == Mode::Proxy)
        };
        let mut changed = None;
        if provider.mode == Mode::Dynamic
            && let Some(rows) = result["tools"].as_array()
            && !rows.is_empty()
        {
            self.load(provider.session, rows);
            changed = Some(rpc::notification(
                "notifications/tools/list_changed",
                json!({}),
            ));
        }
        (
            changed,
            complete(session, id, &ToolResult::structured(result, false)),
        )
    }
}

fn resolve(
    session: &Session,
    envelope: &mut Value,
    args: &mut Value,
    metadata: Option<&str>,
) -> Result<(), RpcError> {
    let empty = json!({});
    let (name, _) = target(args, &empty, metadata)
        .ok_or_else(|| invalid("Expected a target name and optional arguments object"))?;
    envelope["params"]["name"] = json!(name);
    let display_field = metadata.filter(|field| {
        session
            .catalog()
            .get(name)
            .is_some_and(|tool| tool.input_schema["properties"].get(*field).is_none())
    });
    let mut input = args
        .get_mut("arguments")
        .map_or_else(|| json!({}), Value::take);
    let fields = input
        .as_object_mut()
        .ok_or_else(|| invalid("Expected an arguments object"))?;
    if let Some(field) = display_field {
        fields.remove(field);
    }
    envelope["params"]["arguments"] = input;
    Ok(())
}

fn invoke(
    session: &mut Session,
    grant: Option<&Grant>,
    id: Value,
    mut frame: Value,
    mut args: Value,
    metadata: Option<&str>,
) -> Inbound {
    if let Err(error) = resolve(session, &mut frame, &mut args, metadata) {
        return reject(session, id, &error);
    }
    // No application code runs between releasing the helper and admitting
    // the target. Keep the original metadata and progress token. MCP Kit
    // resolves target visibility, schema, byte limits and request context.
    session.finish(&id);
    match session.receive_with_grant(frame, grant) {
        Inbound::InvalidArguments { id, call, .. } => {
            let Some(tool) = session.catalog().get(&call.name) else {
                return reject(session, id, &invalid("Unknown tool"));
            };
            let result = ToolResult::error(vec![Content::text(format!(
                "Invalid tool arguments. Expected inputSchema: {}",
                tool.input_schema
            ))]);
            complete(session, id, &result)
        }
        event => event,
    }
}
