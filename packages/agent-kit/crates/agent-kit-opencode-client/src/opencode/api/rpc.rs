//! Location-aware RPC over a host-authenticated HTTP transport.
//! Keep inputs, results and error details private.
use super::{Api, Error, Request, Response};
use serde_json::{Value, json};

/// A method selected from a reviewed plugin contract.
pub struct Call<'a> {
    pub id: &'a str,
    pub method: &'a str,
    pub directory: Option<&'a str>,
}

/// An application failure is distinct from a framework error and from an
/// unrelated HTTP failure such as an authentication challenge.
pub enum Reply {
    /// A successful call without a value. JSON null is an explicit output.
    Void,
    Output(Value),
    Declared {
        kind: String,
        message: String,
        data: Value,
    },
    Framework(Response),
    Rejected(Response),
}

impl Call<'_> {
    /// Build the envelope. The server validates and transforms the argument.
    ///
    /// # Errors
    /// Refuses empty locations and incompatible routes.
    pub fn prepare(&self, api: &Api<'_>, input: &Value) -> Result<Request, Error> {
        self.prepare_optional(api, Some(input))
    }

    /// Omit the argument for a void method. Pass `Some(&Value::Null)`
    /// to supply an explicit JSON null.
    ///
    /// # Errors
    /// Refuses empty locations and incompatible routes.
    pub fn prepare_optional(&self, api: &Api<'_>, input: Option<&Value>) -> Result<Request, Error> {
        if self.directory.is_some_and(str::is_empty) {
            return Err(Error::Parameters);
        }
        let query = self
            .directory
            .into_iter()
            .map(|s| ("location[directory]".into(), s.into()))
            .collect();
        let request = api.prepare(
            "rpc.call",
            &[("rpcID", self.id), ("method", self.method)],
            query,
            Some(input.map_or_else(|| json!({}), |value| json!({"input":value}))),
        )?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        Ok(request)
    }

    /// Send once. An ambiguous write is never automatically retried.
    ///
    /// # Errors
    /// Refuses invalid calls, failed transports and malformed replies.
    pub fn invoke(
        &self,
        api: &Api<'_>,
        input: &Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Reply, Error> {
        Reply::decode(send(self.prepare(api, input)?)?)
    }
}

impl Reply {
    /// # Errors
    /// Refuses malformed success and error envelopes.
    pub fn decode(mut response: Response) -> Result<Self, Error> {
        if response.status == 200 {
            let mut value = response.json()?;
            if value.as_object().is_some_and(serde_json::Map::is_empty) {
                return Ok(Self::Void);
            }
            if value.get("output").is_none() {
                return Err(Error::Response);
            }
            return Ok(Self::Output(value["output"].take()));
        }
        let Some(body) = response.body.as_mut() else {
            return Ok(Self::Rejected(response));
        };
        let internal = match (response.status, body["_tag"].as_str()) {
            (400, Some("RpcError")) => false,
            (500, Some("RpcInternalError")) => true,
            _ => return Ok(Self::Rejected(response)),
        };
        let kind = body["type"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Error::Response)?;
        let message = body["message"].as_str().ok_or(Error::Response)?;
        if internal && !matches!(kind, "rpc.internal" | "rpc.invalid_output") {
            return Err(Error::Response);
        }
        if kind.starts_with("rpc.") {
            return Ok(Self::Framework(response));
        }
        Ok(Self::Declared {
            kind: kind.to_owned(),
            message: message.to_owned(),
            data: body["data"].take(),
        })
    }
}
