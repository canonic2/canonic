//! Rotate one mirrored argument after listing. The real server checks
//! each request against the active schema before dispatch.
use super::*;
use canonic_agent_kit::{
    mcp::ToolAttempt,
    opencode::{
        api::mcp::{Server, Status},
        mcp::Lease,
        tools::mcp::{self, Exposure, Origin},
    },
};
use canonic_mcp_kit::{Catalog as ServerTools, Tool, http};

#[derive(Clone, Copy)]
enum Change {
    Once,
    Again,
    Incompatible,
    Removed,
    InvalidOutput,
}

#[derive(Default)]
struct History {
    lists: usize,
    calls: Vec<Value>,
    effects: usize,
}

struct Rotating {
    change: Change,
    history: Rc<RefCell<History>>,
}

fn schema(header: &str) -> Value {
    json!({"type":"object","properties":{"key":{"type":"string","x-mcp-header":header}},"required":["key"]})
}

impl Host for Rotating {
    type Body = Cursor<Vec<u8>>;

    fn post(&mut self, request: Request<'_>) -> Result<Reply, Failure> {
        let endpoint = http::Endpoint::new(http::EndpointOptions::default()).expect("endpoint");
        let mut fields: Vec<_> = request
            .headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes()))
            .collect();
        fields.push(("host", b"127.0.0.1"));
        let head = http::RequestHead {
            method: "POST",
            target: "/mcp",
            headers: &fields,
        };
        let http::Exchange::Request(req) = endpoint.receive(&head, &request.body) else {
            panic!("expected MCP request")
        };
        let mut history = self.history.borrow_mut();
        let result = match req.method.as_str() {
            "server/discover" => {
                json!({"supportedVersions":["2026-07-28"],"capabilities":{"tools":{}}})
            }
            "tools/list" => {
                history.lists += 1;
                match (history.lists, self.change) {
                    (1, _) => json!({"tools":[{"name":"lookup","inputSchema":schema("Before")}]}),
                    (2, Change::Removed) => json!({"tools":[]}),
                    (2, Change::Incompatible) => json!({"tools":[{"name":"lookup","inputSchema":{
                        "type":"object","properties":{"key":{"type":"integer","x-mcp-header":"After"}}
                    }}]}),
                    (2, _) => json!({"tools":[{"name":"lookup","inputSchema":schema("After"),
                        "outputSchema":{"type":"object","required":["answer"]}}]}),
                    _ => panic!("unexpected refresh"),
                }
            }
            "tools/call" => {
                history.calls.push(req.message.clone());
                let repeated = history.calls.len() > 1;
                assert_eq!(request.headers.contains_key("mcp-param-before"), !repeated);
                assert_eq!(request.headers.contains_key("mcp-param-after"), repeated);
                let current = if repeated && matches!(self.change, Change::Again) {
                    "Third"
                } else {
                    "After"
                };
                let tools = ServerTools::new(vec![Tool::new("lookup", "Lookup", schema(current))])
                    .expect("catalog");
                if let Err(error) = req.check_parameters(&tools) {
                    assert_eq!(error.status, 400);
                    return Ok(response(error.status, "application/json", error.body));
                }
                history.effects += 1;
                if matches!(self.change, Change::InvalidOutput) {
                    json!({"content":[],"structuredContent":{}})
                } else {
                    json!({"content":[],"structuredContent":{"answer":"done"}})
                }
            }
            _ => panic!("unexpected method"),
        };
        Ok(message(
            200,
            &rpc::success(req.message["id"].clone(), result),
        ))
    }
}

fn start(change: Change, history: &Rc<RefCell<History>>) -> Lease<Http<Rotating>> {
    let plan = plan("http://127.0.0.1/mcp", &json!({}));
    pool()
        .acquire(
            &plan,
            &scope(),
            |_| true,
            |attempt| {
                Http::new(
                    attempt.plan,
                    Rotating {
                        change,
                        history: history.clone(),
                    },
                )
            },
        )
        .expect("lease")
}

#[test]
fn only_a_new_approval_can_disclose_the_changed_header() {
    for allow in [false, true] {
        let history = Rc::default();
        let lease = start(Change::Once, &history);
        let args = json!({"key":"docs"});
        let mut reviews = Vec::new();
        let result = lease
            .with_client(|client| {
                client.refresh(Catalog::Tools).expect("list");
                client.call_with_refresh("lookup", &args, |attempt, definition, input| {
                    assert_eq!(input, &args);
                    let header = if attempt == ToolAttempt::Initial {
                        "Before"
                    } else {
                        "After"
                    };
                    assert_eq!(definition["inputSchema"], schema(header));
                    reviews.push(attempt);
                    attempt == ToolAttempt::Initial || allow
                })
            })
            .expect("healthy connection");
        assert_eq!(reviews, [ToolAttempt::Initial, ToolAttempt::Refreshed]);
        let history = history.borrow();
        assert_eq!(history.lists, 2);
        assert_eq!(history.effects, usize::from(allow));
        assert_eq!(history.calls.len(), 1 + usize::from(allow));
        if allow {
            assert_eq!(
                result.expect("success")["structuredContent"]["answer"],
                "done"
            );
            assert_ne!(history.calls[0]["id"], history.calls[1]["id"]);
            assert_eq!(history.calls[0]["params"], history.calls[1]["params"]);
        } else {
            assert_eq!(result.expect_err("denied").code, "denied");
        }
    }
}

#[test]
fn a_fresh_contract_checks_input_and_output_and_never_loops() {
    for (change, calls, effects) in [
        (Change::Incompatible, 1, 0),
        (Change::Removed, 1, 0),
        (Change::Again, 2, 0),
        (Change::InvalidOutput, 2, 1),
    ] {
        let history = Rc::default();
        let lease = start(change, &history);
        let mut reviews = 0;
        lease
            .with_client(|client| {
                client.refresh(Catalog::Tools).expect("list");
                let error = client
                    .call_with_refresh("lookup", &json!({"key":"docs"}), |_, _, _| {
                        reviews += 1;
                        true
                    })
                    .expect_err("no success");
                if matches!(change, Change::Again) {
                    assert_eq!(error.code, "mcp_header_mismatch");
                    assert!(client.catalog(Catalog::Tools).is_none());
                } else {
                    assert_eq!(error.code, "mcp_protocol");
                }
            })
            .expect("healthy connection");
        let history = history.borrow();
        assert_eq!(
            (history.lists, history.calls.len(), history.effects, reviews),
            (2, calls, effects, calls)
        );
    }
}

#[test]
fn default_and_bound_tools_surface_the_reason_without_resubmitting() {
    for bound in [false, true] {
        let history = Rc::default();
        let lease = start(Change::Once, &history);
        lease
            .with_client(|client| {
                client.refresh(Catalog::Tools).expect("list");
                let args = json!({"key":"private"});
                let result = if bound {
                    let server = Server {
                        name: "docs".into(),
                        status: Status::Connected,
                        integration: None,
                    };
                    let mut tools = mcp::Catalog::new([]);
                    tools
                        .bind(&server, client, false, |_| Some(Exposure::Direct))
                        .expect("bind");
                    let prepare = || {
                        tools
                            .prepare(
                                Origin::Direct { execute: false },
                                "docs_lookup",
                                &args,
                                |_, _| true,
                            )
                            .expect("review")
                    };
                    let first = prepare();
                    let pending = prepare();
                    let result = tools.invoke_detailed(first);
                    assert_eq!(tools.definitions().count(), 0);
                    assert!(tools.invoke(pending).is_err());
                    result
                } else {
                    client.call("lookup", args)
                };
                let error = result.expect_err("rejected by server");
                assert_eq!(error.code, "mcp_header_mismatch");
                assert!(!error.to_string().contains("After"));
                assert!(client.catalog(Catalog::Tools).is_none());
            })
            .expect("healthy connection");
        let history = history.borrow();
        assert_eq!(
            (history.lists, history.calls.len(), history.effects),
            (1, 1, 0)
        );
    }
}
