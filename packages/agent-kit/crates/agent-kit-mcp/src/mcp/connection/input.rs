//! Bounded MCP input rounds on the same authenticated channel.
use super::{Connection, Result, Value, Wire, bounded, invalid, json, rpc};
use canonic_mcp_kit::elicitation::{Request, Requests};
use std::collections::BTreeSet;

/// A validated question for the current operation. The application owns
/// consent, display, cancellation and all external interactions.
pub enum Questions<'a> {
    /// Return one answer object. URL acceptance denotes consent only.
    Legacy {
        method: &'a str,
        id: &'a Value,
        question: &'a Request,
        elicitation_id: Option<&'a str>,
    },
    /// Return an answer object for each key, including explicit dismissals.
    Modern {
        method: &'a str,
        questions: &'a Requests,
    },
}

impl<W: Wire> Connection<W> {
    fn legacy_answer(&mut self, method: &str, id: Value, params: &Value) -> Result<Value> {
        let version = self.server["protocolVersion"]
            .as_str()
            .ok_or_else(invalid)?;
        let elicitation_id = params
            .get("elicitationId")
            .map(|v| v.as_str().ok_or_else(invalid))
            .transpose()?;
        let question = Request::from_params(params, elicitation_id).map_err(|_| invalid())?;
        if !matches!(version, "2025-06-18" | "2025-11-25")
            || (question.mode() == "url" && (version != "2025-11-25" || elicitation_id.is_none()))
            || (question.mode() == "form" && elicitation_id.is_some())
        {
            return Err(invalid());
        }
        question
            .require_capability(&self.capabilities)
            .map_err(|_| invalid())?;
        let answer = self
            .wire
            .answer(Questions::Legacy {
                method,
                id: &id,
                question: &question,
                elicitation_id,
            })
            .map_err(|_| invalid())?;
        let response = question.answer(&answer).map_err(|_| invalid())?;
        let frame = rpc::success(id, response.as_value());
        bounded(&frame)?;
        Ok(frame)
    }

    fn continuation(&mut self, method: &str, original: &Value, result: &Value) -> Result<Value> {
        let state = result.get("requestState");
        if state.is_some_and(|v| v.as_str().is_none_or(|s| s.len() > 65_536))
            || result.get("content").is_some()
            || result.get("isError").is_some()
            || result.get("structuredContent").is_some()
        {
            return Err(invalid());
        }
        let questions = Requests::restore(&result["inputRequests"]).map_err(|_| invalid())?;
        questions
            .require_capabilities(&self.capabilities)
            .map_err(|_| invalid())?;
        let raw = self
            .wire
            .answer(Questions::Modern {
                method,
                questions: &questions,
            })
            .map_err(|_| invalid())?;
        let answers = questions.answers(&raw).map_err(|_| invalid())?;
        if answers.len()
            != result["inputRequests"]
                .as_object()
                .ok_or_else(invalid)?
                .len()
            || answers.len() != raw.as_object().ok_or_else(invalid)?.len()
        {
            return Err(invalid());
        }
        let mut params = original.clone();
        let fields = params.as_object_mut().ok_or_else(invalid)?;
        fields.remove("requestState");
        if let Some(value) = state {
            fields.insert("requestState".into(), value.clone());
        }
        fields.insert(
            "inputResponses".into(),
            Value::Object(
                answers
                    .into_iter()
                    .map(|(key, reply)| (key, reply.as_value()))
                    .collect(),
            ),
        );
        Ok(params)
    }

    fn request_frame(&mut self, method: &str, params: Value) -> Result<(u64, Value)> {
        let sequence = self.next;
        let frame = rpc::request(json!(sequence), method, params);
        bounded(&frame)?;
        self.next = sequence.checked_add(1).ok_or_else(invalid)?;
        Ok((sequence, frame))
    }

    pub(in crate::mcp) fn listen_frame(
        &mut self,
        filter: &crate::mcp::subscription::Filter,
    ) -> Result<(u64, Value)> {
        if filter.events_list_changed
            && (!self.supports_events()
                || self.server["capabilities"]["extensions"][crate::mcp::events::EXTENSION]["listChanged"]
                    != true)
        {
            return Err(invalid());
        }
        self.stream_frame("subscriptions/listen", json!({"notifications":filter}))
    }

    pub(in crate::mcp) fn stream_frame(
        &mut self,
        method: &str,
        mut params: Value,
    ) -> Result<(u64, Value)> {
        if self.failed {
            return Err(invalid());
        }
        let meta = self.metadata.as_ref().ok_or_else(invalid)?;
        params["_meta"].clone_from(meta);
        self.request_frame(method, params)
    }

    pub(super) fn exchange(&mut self, method: &str, params: Value) -> Result<Value> {
        let mut remaining = if matches!(method, "tools/call" | "resources/read" | "prompts/get") {
            self.wire.input_limit()
        } else {
            0
        };
        let original = (self.metadata.is_some() && remaining > 0).then(|| params.clone());
        let mut seen = BTreeSet::new();
        let (mut sequence, mut frame) = self.request_frame(method, params)?;
        self.failed = true;
        loop {
            let response = self.wire.exchange(frame)?.ok_or_else(invalid)?;
            if method == "resources/read" {
                crate::mcp::bounded_by(&response, self.read_limit)?;
            } else {
                bounded(&response)?;
            }
            match rpc::classify(response).map_err(|_| invalid())? {
                rpc::Message::Request {
                    id,
                    method: request,
                    params,
                } if request == "elicitation/create"
                    && self.metadata.is_none()
                    && remaining > 0 =>
                {
                    if !seen.insert(id.to_string()) {
                        return Err(invalid());
                    }
                    frame = self.legacy_answer(method, id, &params)?;
                    remaining -= 1;
                }
                rpc::Message::Response {
                    id,
                    outcome: Some(reply),
                } if id == sequence => {
                    if let (Some(base), Ok(result)) = (&original, &reply)
                        && result["resultType"] == "input_required"
                    {
                        remaining = remaining.checked_sub(1).ok_or_else(invalid)?;
                        let params = self.continuation(method, base, result)?;
                        (sequence, frame) = self.request_frame(method, params)?;
                        continue;
                    }
                    self.failed = false;
                    return reply
                        .map_err(|reason| remote_error(method, &reason, self.metadata.is_some()));
                }
                _ => return Err(invalid()),
            }
        }
    }
}

fn remote_error(method: &str, reason: &Value, modern: bool) -> crate::relay::Error {
    if method == "server/discover"
        && (reason["code"] == rpc::METHOD_NOT_FOUND
            || reason["code"] == rpc::UNSUPPORTED_PROTOCOL_VERSION)
    {
        crate::relay::error("mcp_unsupported", "MCP discovery not supported")
    } else if method == "initialize"
        && reason["code"] == rpc::UNSUPPORTED_PROTOCOL_VERSION
        && reason["data"]["supported"]
            .as_array()
            .is_some_and(|versions| {
                versions.iter().all(Value::is_string)
                    && versions
                        .iter()
                        .any(|v| v == canonic_mcp_kit::modern::PROTOCOL_VERSION)
            })
    {
        crate::relay::error("mcp_requires_discovery", "MCP peer advertises discovery")
    } else if modern
        && matches!(
            method,
            "tools/call" | "events/poll" | "events/subscribe" | "events/unsubscribe"
        )
        && reason["code"] == rpc::HEADER_MISMATCH
    {
        crate::relay::error(crate::mcp::HEADER_MISMATCH, "MCP request headers changed")
    } else {
        crate::relay::error("mcp_remote", "The MCP operation failed")
    }
}
