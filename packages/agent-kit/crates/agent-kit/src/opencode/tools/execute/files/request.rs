use super::{
    Backend, Body, Change, Check, Context, Deserialize, Error, Handle, Instant, Kind, Resource,
    Streams, Value, download, json,
};

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Text,
    Bytes,
    Exists,
    Stat,
    Write,
    Append,
    Delete,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Input {
    Response(u64),
    Text(String),
    Bytes(Vec<u8>),
    File(Handle),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::opencode::tools::execute) struct Request {
    op: Operation,
    handle: Handle,
    data: Option<Input>,
}

pub(super) fn validate(handle: &Handle) -> Result<(), Error> {
    if handle.path.is_empty() || handle.path.contains('\0') {
        return Err(Error::Input);
    }
    Ok(())
}

pub(super) fn admit(
    api: &mut dyn Backend,
    action: &'static str,
    path: &str,
    context: Context<'_>,
) -> Result<(), Error> {
    if !api.allow(Check {
        action,
        resource: Resource::Literal(path),
        remember: None,
    }) {
        return Err(Error::Target);
    }
    if context.cancel.stopped() || Instant::now() >= context.deadline {
        return Err(Error::Limit);
    }
    Ok(())
}

impl Request {
    pub(in crate::opencode::tools::execute) fn parse(input: Value) -> Result<Self, Error> {
        let request: Self = serde_json::from_value(input).map_err(|_| Error::Input)?;
        validate(&request.handle)?;
        if let Some(Input::File(source)) = &request.data {
            validate(source)?;
        }
        if matches!(request.op, Operation::Write | Operation::Append) != request.data.is_some()
            || (!request.handle.slices.is_empty() && request.edit())
        {
            return Err(Error::Input);
        }
        Ok(request)
    }

    fn edit(&self) -> bool {
        matches!(
            self.op,
            Operation::Write | Operation::Append | Operation::Delete
        )
    }

    pub(super) fn perform(
        self,
        api: &mut dyn Backend,
        context: Context<'_>,
        limit: usize,
        streams: &mut Streams,
    ) -> Result<Value, Error> {
        let path = self.handle.path();
        // Take ownership before approval so a denied destination cancels
        // the unread source without exposing any bytes to the script.
        let response = match &self.data {
            Some(Input::Response(key)) => Some(streams.take(*key)?),
            _ => None,
        };
        admit(
            api,
            if self.edit() { "edit" } else { "read" },
            path,
            context,
        )?;
        match self.op {
            Operation::Stat => Ok(json!(api.stat(path, context)?)),
            Operation::Exists => Ok(Value::Bool(
                api.stat(path, context)?
                    .is_some_and(|s| s.kind == Kind::File),
            )),
            Operation::Text | Operation::Bytes => {
                let body = api.open(&self.handle, context)?;
                if body.remaining() > api.read_limit() {
                    return Err(Error::Target);
                }
                download::materialize(body, matches!(self.op, Operation::Bytes), limit)
            }
            Operation::Delete => {
                api.apply(path, Change::Delete, context)?;
                Ok(Value::Null)
            }
            Operation::Write | Operation::Append => {
                let mut body = match self.data.ok_or(Error::Input)? {
                    Input::Response(_) => response.ok_or(Error::Input)?,
                    Input::Text(text) => Body::inline(text.into_bytes()),
                    Input::Bytes(bytes) => Body::inline(bytes),
                    Input::File(source) => {
                        admit(api, "read", source.path(), context)?;
                        api.open(&source, context)?
                    }
                };
                let change = if matches!(self.op, Operation::Write) {
                    Change::Write(&mut body)
                } else {
                    Change::Append(&mut body)
                };
                api.apply(path, change, context)?;
                if body.streaming || body.remaining() != 0 {
                    return Err(Error::Partial);
                }
                Ok(body.transferred.into())
            }
        }
    }
}
