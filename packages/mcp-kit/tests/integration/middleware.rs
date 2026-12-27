//! Middleware wraps only valid work dispatched through the original scheduler.
use crate::fixture::{Events, Latch, Script, WAIT, catalog, text, tool_name};
use canonic_mcp_kit::{
    ModernOptions, ServerInfo,
    middleware::{Layer, Next, RateLimit, SpanStatus, Stack, Telemetry},
    modern, rpc,
    stdio::{Options, Outcome, observation_channel},
    testing::Host,
};
use serde_json::{Value, json};
use std::{error::Error, sync::Arc, time::Duration};

struct Record(&'static str, Events);

impl Layer for Record {
    fn setup(&self) -> Result<(), String> {
        self.1.record(format!("start {}", self.0));
        if self.0 == "refuse" {
            return Err("service not ready".into());
        }
        Ok(())
    }

    fn handle(&self, next: Next<'_>) -> Outcome {
        self.1.record(format!("enter {}", self.0));
        let result = next.run();
        self.1.record(format!("leave {}", self.0));
        result
    }

    fn teardown(&self) {
        self.1.record(format!("stop {}", self.0));
    }
}

fn options() -> Options {
    let mut options = Options::default();
    options.session.modern = Some(ModernOptions::new(ServerInfo::new("acme", "1")));
    options
}

fn params(name: &str, arguments: Value) -> Value {
    let mut params = json!({"name":name,"_meta":{
        modern::VERSION_KEY:modern::PROTOCOL_VERSION, modern::CAPABILITIES_KEY:{},
        "traceparent":"00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
        "baggage":"detail=private-payload"
    }});
    params["arguments"] = arguments;
    params
}

#[test]
fn excessive_layer_count_is_rejected_before_any_setup() {
    let events = Events::new();
    let layers = (0..33)
        .map(|_| Box::new(Record("unused", events.clone())) as Box<dyn Layer>)
        .collect();
    assert!(Stack::start(Script::new(|_, _| unreachable!()), layers).is_err());
    assert_eq!(events.none_within(Duration::ZERO), None);
}

#[test]
fn startup_failure_rolls_back_only_the_services_that_started() {
    let events = Events::new();
    let layers = ["first", "second", "refuse", "last"]
        .into_iter()
        .map(|name| Box::new(Record(name, events.clone())) as Box<dyn Layer>)
        .collect();
    let result = Stack::start(Script::new(|_, _| unreachable!()), layers);
    assert!(matches!(result,Err(error) if error.index == 2));
    for event in [
        "start first",
        "start second",
        "start refuse",
        "stop second",
        "stop first",
    ] {
        assert_eq!(events.next(), event);
    }
    assert_eq!(events.none_within(Duration::ZERO), None);
}

#[test]
fn layers_unwind_in_order_and_never_see_invalid_arguments() -> Result<(), Box<dyn Error>> {
    let events = Events::new();
    let work = events.clone();
    let script = Script::new(move |_, _| {
        work.record("work");
        Outcome::Method(Err(canonic_mcp_kit::RpcError::new(
            rpc::SERVER_ERROR,
            "refused",
        )))
    });
    let layers = ["outer", "inner"]
        .into_iter()
        .map(|name| Box::new(Record(name, events.clone())) as Box<dyn Layer>)
        .collect();
    let host = Host::start(
        Arc::new(Stack::start(script, layers)?),
        catalog(),
        options(),
    )?;
    host.request(
        json!(1),
        "tools/call",
        params("acme_echo", json!({"message":false})),
    )?;
    assert_eq!(host.recv(WAIT)?["result"]["isError"], true);
    host.request(json!(2), "tools/call", params("acme_echo", json!({})))?;
    assert_eq!(host.recv(WAIT)?["error"]["message"], "refused");
    host.finish(WAIT)?;
    for event in [
        "start outer",
        "start inner",
        "enter outer",
        "enter inner",
        "work",
        "leave inner",
        "leave outer",
        "stop inner",
        "stop outer",
    ] {
        assert_eq!(events.next(), event);
    }
    assert_eq!(events.none_within(Duration::ZERO), None);
    Ok(())
}

#[test]
fn rate_rejections_and_full_telemetry_never_block_other_scopes() -> Result<(), Box<dyn Error>> {
    let events = Events::new();
    let work = events.clone();
    let script = Script::new(move |request, _| {
        work.record(tool_name(&request));
        text("private-payload")
    });
    let (spans, receiver) = Telemetry::channel(1)?;
    let limit = RateLimit::new(1, Duration::from_secs(60), 2, |request, _| {
        Some(tool_name(request).to_owned())
    })?;
    let stack = Stack::start(script, vec![Box::new(spans.clone()), Box::new(limit)])?;
    let (observations, _records) = observation_channel(256)?;
    let mut config = options();
    config.observations = Some(observations);
    let host = Host::start(Arc::new(stack), catalog(), config)?;
    for (id, name) in [(1, "acme_echo"), (2, "acme_echo"), (3, "acme_change")] {
        host.request(
            json!(id),
            "tools/call",
            params(name, json!({"message":"private-payload"})),
        )?;
        let reply = host.recv(WAIT)?;
        if id == 2 {
            assert_eq!(reply["error"]["code"], rpc::SERVER_ERROR);
        } else {
            assert_eq!(reply["result"]["isError"], false);
        }
    }
    host.finish(WAIT)?;
    assert_eq!(events.next(), "acme_echo");
    assert_eq!(events.next(), "acme_change");
    assert_eq!(spans.dropped(), 2);
    let span = receiver.try_recv()?;
    assert_eq!(span.status, SpanStatus::Returned);
    assert!(span.observation_ids.is_some());
    assert_eq!(
        span.trace_id.as_deref(),
        Some("0123456789abcdef0123456789abcdef")
    );
    assert_eq!(span.parent_id.as_deref(), Some("0123456789abcdef"));
    assert!(!format!("{span:?}").contains("private-payload"));
    Ok(())
}

#[test]
fn cancellation_closes_a_span_before_layer_teardown() -> Result<(), Box<dyn Error>> {
    let events = Events::new();
    let work = events.clone();
    let latch = Latch::default();
    let script = Script::new(move |_, context| {
        work.record("running");
        assert!(!latch.wait(context));
        text("late")
    });
    let (spans, receiver) = Telemetry::channel(1)?;
    let stack = Stack::start(script, vec![Box::new(spans)])?;
    let host = Host::start(Arc::new(stack), catalog(), options())?;
    host.request(json!(1), "tools/call", params("acme_echo", json!({})))?;
    assert_eq!(events.next(), "running");
    host.cancel(json!(1))?;
    assert_eq!(receiver.recv_timeout(WAIT)?.status, SpanStatus::Interrupted);
    assert_eq!(host.finish(WAIT)?, Vec::<Value>::new());
    Ok(())
}
