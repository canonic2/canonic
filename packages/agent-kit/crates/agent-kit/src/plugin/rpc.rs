use super::{Error, Limits, Plugin, PreparedSchema, Value, json};
use crate::sessions::Exchange;

/// Schema handles live only for this child. Do not share them across processes.
pub(super) struct Registry {
    host: super::Host,
    directory: Option<String>,
    validators: Vec<PreparedSchema>,
    schema_bytes: u64,
    methods: Value,
    events: Vec<Value>,
    pending_bytes: u64,
}

impl Registry {
    pub(super) fn new(location: &Value, host: super::Host) -> Self {
        Self {
            host,
            directory: location["directory"].as_str().map(str::to_owned),
            validators: Vec::new(),
            schema_bytes: 0,
            methods: json!({}),
            events: Vec::new(),
            pending_bytes: 0,
        }
    }

    fn check(&mut self, request: &Value, limits: Limits) -> Result<Value, Error> {
        if let Some(schema) = request.get("schema") {
            Self::account(&mut self.schema_bytes, schema, limits)?;
            if self.validators.len() >= 1024 {
                return Err(Error::Limit);
            }
            let key = self.validators.len();
            self.validators
                .push(PreparedSchema::new(schema).map_err(|_| Error::Response)?);
            return Ok(json!(key));
        }
        let validator = request["key"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| self.validators.get(n))
            .ok_or(Error::Response)?;
        let input = request.get("value").ok_or(Error::Response)?;
        Ok(Value::Bool(validator.validate(input).is_ok()))
    }

    fn account(total: &mut u64, value: &Value, limits: Limits) -> Result<(), Error> {
        let bytes = serde_json::to_vec(value).map_err(|_| Error::Response)?;
        *total = total
            .checked_add(bytes.len() as u64)
            .filter(|n| *n <= limits.output_bytes)
            .ok_or(Error::Limit)?;
        Ok(())
    }

    fn enqueue(&mut self, event: Value, limits: Limits) -> Result<(), Error> {
        if self.directory.is_none()
            || event["location"]["directory"].as_str() != self.directory.as_deref()
            || !event["type"]
                .as_str()
                .is_some_and(|s| s.starts_with("rpc."))
            || !event["data"].is_object()
        {
            return Err(Error::Response);
        }
        Self::account(&mut self.pending_bytes, &event, limits)?;
        self.events.push(event);
        Ok(())
    }

    pub(super) async fn receive(
        &mut self,
        exchange: &mut Exchange,
        id: u64,
        limits: Limits,
        interrupt: Option<&super::Interrupt>,
    ) -> Result<Option<Value>, Error> {
        let mut control = super::interrupt::Control::new(interrupt);
        loop {
            let mut frame = control.next(exchange, id).await?;
            if frame["id"] != id || frame.get("failed").is_some() {
                return Err(Error::Response);
            }
            if let Some(request) = frame.get_mut("check") {
                let result = if control.cancelled()
                    && (request.get("peer").is_some() || request.get("service").is_some())
                {
                    json!({"denied":true})
                } else if request.get("peer").is_some() {
                    self.host.peer(request, self.directory.as_deref()).await
                } else if request.get("service").is_some() {
                    self.host.respond(request).await?
                } else {
                    self.check(request, limits)?
                };
                let mut reply = serde_json::to_vec(&json!({"id":id,"result":result}))
                    .map_err(|_| Error::Response)?;
                reply.push(b'\n');
                if reply.len() as u64 > limits.record_bytes {
                    return Err(Error::Limit);
                }
                exchange.send(&reply).await?;
            } else if let Some(event) = frame.get_mut("event") {
                self.enqueue(event.take(), limits)?;
            } else {
                if !frame["rpcs"].is_object() {
                    return Err(Error::Response);
                }
                self.methods = frame["rpcs"].take();
                if control.sent && frame["interrupted"] == true && frame.get("value").is_none() {
                    return Ok(None);
                }
                if frame.get("interrupted").is_some() || !frame["value"].is_object() {
                    return Err(Error::Response);
                }
                return Ok(Some(frame["value"].take()));
            }
        }
    }
}

impl Plugin {
    /// Deliver a reviewed event to RPC listeners in this process. The host
    /// authenticates its source and checks the name, data and disclosure
    /// policy. The receiving plugin does not republish the event.
    ///
    /// # Errors
    /// Rejects disabled delivery, foreign locations, non-RPC events, denied
    /// events and failed exchanges. Only a full queue is safe to retry.
    #[cfg(feature = "opencode")]
    pub async fn rpc_event(
        &mut self,
        event: &crate::opencode::api::events::Event,
        approve: impl FnOnce(&Value) -> bool,
    ) -> Result<super::EventDelivery, Error> {
        if !self.accepts_events
            || !event.kind().starts_with("rpc.")
            || event.directory() != self.rpc.directory.as_deref()
            || !approve(event.raw())
        {
            return Err(Error::Request);
        }
        self.deliver("rpcEvent", event.raw()).await
    }

    /// Active RPC IDs and their method names as of the last complete exchange.
    /// Inspect again after each call because a plugin can dispose a registration.
    #[must_use]
    pub fn rpc_methods(&self) -> &Value {
        &self.rpc.methods
    }

    /// Drain private event envelopes in emission order. Validate and authorize
    /// before forwarding. Undrained events share the configured output bound.
    #[must_use]
    pub fn take_events(&mut self) -> Vec<Value> {
        self.rpc.pending_bytes = 0;
        std::mem::take(&mut self.rpc.events)
    }

    /// Invoke a registered method at this plugin's fixed location. The host
    /// reviews the wire argument before the trusted plugin can transform it.
    /// Decode the returned response with the RPC client or serve it directly
    /// after applying the application's disclosure policy.
    ///
    /// # Errors
    /// Refuses a different location, unknown methods, invalid wire inputs,
    /// denied calls or process failures. Method failures are HTTP responses.
    #[cfg(feature = "opencode")]
    pub async fn rpc(
        &mut self,
        call: &crate::opencode::api::rpc::Call<'_>,
        input: Value,
        approve: impl FnOnce(&Value) -> bool,
    ) -> Result<crate::opencode::api::Response, Error> {
        self.rpc_with(call, input, approve, None)
            .await?
            .ok_or(Error::Response)
    }

    /// Invoke an RPC with optional cooperative cancellation. None means
    /// the call was skipped or the child observed cancellation. Prior
    /// effects and events remain possible even without a method result.
    ///
    /// # Errors
    /// Reports the same admission and process failures as [`Self::rpc`].
    #[cfg(feature = "opencode")]
    pub async fn rpc_with(
        &mut self,
        call: &crate::opencode::api::rpc::Call<'_>,
        input: Value,
        approve: impl FnOnce(&Value) -> bool,
        interrupt: Option<&super::Interrupt>,
    ) -> Result<Option<crate::opencode::api::Response>, Error> {
        self.rpc_optional_with(
            call,
            Some(input),
            |value| value.is_some_and(approve),
            interrupt,
        )
        .await
    }

    /// Invoke a method with a possibly omitted argument. Authorize
    /// absence separately from an explicit null. On cancellation the
    /// outer option is empty, even for methods with a void result.
    ///
    /// # Errors
    /// Reports the same admission and process failures as [`Self::rpc`].
    #[cfg(feature = "opencode")]
    pub async fn rpc_optional_with(
        &mut self,
        call: &crate::opencode::api::rpc::Call<'_>,
        input: Option<Value>,
        approve: impl FnOnce(Option<&Value>) -> bool,
        interrupt: Option<&super::Interrupt>,
    ) -> Result<Option<crate::opencode::api::Response>, Error> {
        if interrupt.is_some_and(super::Interrupt::cancelled) {
            return Ok(None);
        }
        if call.directory.is_some() && call.directory != self.rpc.directory.as_deref()
            || !self.rpc.methods[call.id]
                .as_array()
                .is_some_and(|methods| methods.iter().any(|name| name == call.method))
            || !approve(input.as_ref())
        {
            return Err(Error::Request);
        }
        let mut payload = json!({"id":call.id,"method":call.method});
        if let Some(value) = input {
            payload["input"] = value;
        }
        let Some(mut reply) = self.invoke_with("rpc", payload, interrupt).await? else {
            return Ok(None);
        };
        let status = reply["status"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|n| matches!(n, 200 | 400 | 500))
            .ok_or(Error::Response)?;
        if !reply["body"].is_object() {
            return Err(Error::Response);
        }
        Ok(Some(crate::opencode::api::Response {
            status,
            body: Some(reply["body"].take()),
        }))
    }
}
