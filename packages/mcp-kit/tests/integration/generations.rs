//! One real driver/session across changed application handlers and old waits.
//! Native image authentication and product adapters have separate fixtures.
use super::fixture::{self, Events, Host, Script, result_text, text};
use canonic_mcp_kit::{
    Decision, RpcError,
    stdio::{Confirm, Context, Lane, Options, Outcome, Request},
    worker::{
        Contract, Error, Failure,
        generations::{Frontend, Implementation, Origin, Protocol, Router},
    },
};
use canonic_supervisor_kit::{self as process, generations::Backend, protocol::Identity};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Handler = dyn Fn(Request, &Context) -> Result<Outcome, Failure> + Send + Sync;
struct Application {
    identity: Identity,
    protocol: Protocol,
    contract: Contract,
    call: Box<Handler>,
    retired: Events,
    settled: Arc<AtomicBool>,
}
impl Backend for Application {
    fn identity(&self) -> &Identity {
        &self.identity
    }
    fn retire(&self, _: Instant) -> process::Result<()> {
        self.retired.record(&self.identity.manager_id);
        Ok(())
    }
}
impl Implementation for Application {
    fn protocol(&self) -> Protocol {
        self.protocol
    }
    fn contract(&self) -> &Contract {
        &self.contract
    }
    fn call(&self, request: Request, context: &Context) -> Result<Outcome, Failure> {
        (self.call)(request, context)
    }
    fn settled(&self) -> process::Result<bool> {
        Ok(self.settled.load(Ordering::Acquire))
    }
}

#[derive(Default)]
struct Routes(Mutex<BTreeMap<String, Arc<Origin>>>);
impl Router for Routes {
    fn origin(
        &self,
        request: &Request,
        context: Option<&canonic_mcp_kit::RequestContext>,
    ) -> Result<Option<Arc<Origin>>, Error> {
        if let Some(token) = context.and_then(|context| context.request_state.as_deref()) {
            return self
                .0
                .lock()
                .unwrap()
                .get(token)
                .cloned()
                .map(Some)
                .ok_or(Error::Contract);
        }
        let Some(token) = fixture::arguments(request)["message"]
            .as_str()
            .and_then(|message| message.strip_prefix("continue:"))
        else {
            return Ok(None);
        };
        self.0
            .lock()
            .unwrap()
            .get(token)
            .cloned()
            .map(Some)
            .ok_or(Error::Contract)
    }
}

fn options() -> Options {
    Options {
        lanes: vec![Lane::new("application", 2, 8)],
        ..Options::default()
    }
}
fn contract(options: &Options) -> Contract {
    Contract::new(
        &fixture::catalog(),
        options,
        json!({"application":1,"admission":1,"authority":1}),
        1024,
    )
    .unwrap()
}
fn application(
    id: &str,
    contract: Contract,
    retired: Events,
    call: impl Fn(Request, &Context) -> Result<Outcome, Failure> + Send + Sync + 'static,
) -> Arc<Application> {
    Arc::new(Application {
        identity: Identity {
            manager_id: id.into(),
            build: if id == "old" { "1.0.0" } else { "2.0.0" }.into(),
            protocol: 1,
            control_version: 1,
            capabilities: Vec::new(),
        },
        protocol: Protocol::V1,
        contract,
        call: Box::new(call),
        retired,
        settled: Arc::new(AtomicBool::new(false)),
    })
}
fn host(frontend: Arc<Frontend>, mut options: Options, capabilities: Value) -> Host {
    options.generations = Some(frontend);
    Host::ready(
        Script::new(|_, _| panic!("resident handler ran application work")),
        options,
        capabilities,
    )
}
fn reap(frontend: &Frontend, count: usize) {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        frontend.reap(until).unwrap();
        if frontend.status().generations.len() == count {
            return;
        }
        assert!(
            Instant::now() < until,
            "generation obligations did not settle"
        );
        std::thread::yield_now();
    }
}

#[test]
fn retained_pipe_uses_changed_handler_while_old_approval_stays_answerable() {
    let options = options();
    let declared = contract(&options);
    let retired = Events::new();
    let old = application("old", declared.clone(), retired.clone(), |_, _| {
        Ok(Outcome::Confirm(Confirm::new(
            "Old approval?",
            |decision, _| {
                assert_eq!(decision, Decision::Accepted);
                text("old approved")
            },
        )))
    });
    let frontend = Frontend::new(old, Arc::new(Routes::default()), 2, 32, 65536).unwrap();
    let host = host(
        frontend.clone(),
        options,
        json!({"elicitation":{"form":{}}}),
    );
    host.call(1, "acme_change", json!({}));
    let question = host.recv();
    assert_eq!(question["method"], "elicitation/create");
    let next = application("new", declared, retired.clone(), |_, _| {
        Ok(text("changed handler"))
    });
    frontend.replace(|| Ok(next)).unwrap();
    host.call(2, "acme_echo", json!({}));
    let reply = host.recv();
    assert_eq!(reply["id"], 2);
    assert_eq!(result_text(&reply), "changed handler");
    frontend
        .reap(Instant::now() + Duration::from_secs(1))
        .unwrap();
    assert_eq!(frontend.status().generations.len(), 2);
    assert!(retired.none_within(Duration::from_millis(20)).is_none());
    let launched = AtomicBool::new(false);
    assert!(
        frontend
            .replace(|| {
                launched.store(true, Ordering::Release);
                unreachable!()
            })
            .is_err()
    );
    assert!(
        !launched.load(Ordering::Acquire),
        "capacity is checked before launch"
    );
    host.send(&json!({"jsonrpc":"2.0","id":question["id"],"result":{"action":"accept","content":{"confirm":true}}}));
    assert_eq!(result_text(&host.recv()), "old approved");
    reap(&frontend, 1);
    assert_eq!(retired.next(), "old");
    assert!(host.finish().0.is_ok());
    assert_eq!(retired.next(), "new");
}

#[test]
fn workflow_continuation_uses_exact_origin_and_stale_token_is_refused() {
    let options = options();
    let declared = contract(&options);
    let routes = Arc::new(Routes::default());
    let source = routes.clone();
    let retired = Events::new();
    let old = application(
        "old",
        declared.clone(),
        retired.clone(),
        move |request, context| {
            if fixture::arguments(&request)["message"] == "start" {
                source.0.lock().unwrap().insert(
                    "owned".into(),
                    Arc::new(context.generation_origin().unwrap().unwrap()),
                );
                Ok(text("owned"))
            } else {
                source.0.lock().unwrap().remove("owned");
                Ok(text("old continuation"))
            }
        },
    );
    let frontend = Frontend::new(old, routes, 2, 32, 65536).unwrap();
    let host = host(frontend.clone(), options, json!({}));
    host.call(1, "acme_echo", json!({"message":"start"}));
    assert_eq!(result_text(&host.recv()), "owned");
    frontend
        .replace(|| {
            Ok(application("new", declared, retired.clone(), |_, _| {
                Ok(text("new"))
            }))
        })
        .unwrap();
    host.call(2, "acme_echo", json!({}));
    assert_eq!(result_text(&host.recv()), "new");
    host.call(3, "acme_echo", json!({"message":"continue:owned"}));
    assert_eq!(result_text(&host.recv()), "old continuation");
    reap(&frontend, 1);
    host.call(4, "acme_echo", json!({"message":"continue:owned"}));
    assert!(host.recv().get("error").is_some());
    assert!(host.finish().0.is_ok());
}

#[test]
fn incompatible_candidate_cleans_up_without_interrupting_old_serving() {
    let options = options();
    let declared = contract(&options);
    let retired = Events::new();
    let frontend = Frontend::new(
        application("old", declared.clone(), retired.clone(), |_, _| {
            Ok(text("old"))
        }),
        Arc::new(Routes::default()),
        2,
        32,
        65536,
    )
    .unwrap();
    let host = host(frontend.clone(), options, json!({}));
    let mut bad = application("bad", declared, retired.clone(), |_, _| {
        panic!("incompatible application ran")
    });
    Arc::get_mut(&mut bad).unwrap().protocol.handles = 2;
    assert!(matches!(frontend.replace(|| Ok(bad)), Err(Error::Contract)));
    host.call(1, "acme_echo", json!({}));
    assert_eq!(result_text(&host.recv()), "old");
    reap(&frontend, 1);
    assert_eq!(retired.next(), "bad");
    assert!(host.finish().0.is_ok());
}

#[test]
fn changed_budget_start_is_an_incompatible_broker_contract() {
    let mut options = options();
    let retired = Events::new();
    let old = application("old", contract(&options), retired.clone(), |_, _| {
        Ok(text("old"))
    });
    let frontend = Frontend::new(old, Arc::new(Routes::default()), 2, 32, 65536).unwrap();
    options.budget_start = canonic_mcp_kit::stdio::BudgetStart::Never;
    let candidate = application("new", contract(&options), retired, |_, _| {
        panic!("changed scheduling policy was admitted")
    });
    assert!(matches!(
        frontend.replace(|| Ok(candidate)),
        Err(Error::Contract)
    ));
    reap(&frontend, 1);
    frontend.close();
    reap(&frontend, 0);
}

#[test]
fn uncertain_old_assignment_is_never_replayed_or_retired_without_proof() {
    let options = options();
    let declared = contract(&options);
    let retired = Events::new();
    let called = Events::new();
    let events = called.clone();
    let old = application("old", declared.clone(), retired.clone(), move |_, _| {
        events.record("effect");
        Err(Failure::Uncertain(RpcError::new(
            -32603,
            "uncertain effect",
        )))
    });
    let settled = old.settled.clone();
    let frontend = Frontend::new(old, Arc::new(Routes::default()), 2, 32, 65536).unwrap();
    let host = host(frontend.clone(), options, json!({}));
    host.call(1, "acme_change", json!({}));
    assert!(host.recv().get("error").is_some());
    assert_eq!(called.next(), "effect");
    frontend
        .replace(|| {
            Ok(application("new", declared, retired.clone(), |_, _| {
                Ok(text("new"))
            }))
        })
        .unwrap();
    host.call(2, "acme_echo", json!({}));
    assert_eq!(result_text(&host.recv()), "new");
    frontend
        .reap(Instant::now() + Duration::from_secs(1))
        .unwrap();
    assert_eq!(frontend.status().generations.len(), 2);
    assert!(called.none_within(Duration::from_millis(20)).is_none());
    assert!(retired.none_within(Duration::from_millis(20)).is_none());
    settled.store(true, Ordering::Release);
    reap(&frontend, 1);
    assert_eq!(retired.next(), "old");
    assert!(host.finish().0.is_ok());
}

#[test]
fn cancelling_old_question_does_not_cancel_new_generation() {
    let options = options();
    let declared = contract(&options);
    let retired = Events::new();
    let old = application("old", declared.clone(), retired.clone(), |_, _| {
        Ok(Outcome::Confirm(Confirm::new("Wait?", |_, _| {
            panic!("cancelled continuation resumed")
        })))
    });
    let frontend = Frontend::new(old, Arc::new(Routes::default()), 2, 32, 65536).unwrap();
    let host = host(
        frontend.clone(),
        options,
        json!({"elicitation":{"form":{}}}),
    );
    host.call(1, "acme_change", json!({}));
    let question = host.recv();
    frontend
        .replace(|| {
            Ok(application("new", declared, retired.clone(), |_, _| {
                Ok(text("new"))
            }))
        })
        .unwrap();
    host.cancel(1);
    let withdrawn = host.recv();
    assert_eq!(withdrawn["method"], "notifications/cancelled");
    assert_eq!(withdrawn["params"]["requestId"], question["id"]);
    host.send(&json!({"jsonrpc":"2.0","id":question["id"],"result":{"action":"accept","content":{"confirm":true}}}));
    host.call(2, "acme_echo", json!({}));
    assert_eq!(result_text(&host.recv()), "new");
    reap(&frontend, 1);
    assert!(host.finish().0.is_ok());
}

#[test]
fn modern_retry_routes_by_original_state_and_keeps_request_local_capabilities() {
    let mut options = options();
    options.session.modern = Some(canonic_mcp_kit::ModernOptions::new(
        canonic_mcp_kit::ServerInfo::new("acme", "1.0.0"),
    ));
    let declared = contract(&options);
    let routes = Arc::new(Routes::default());
    let source = routes.clone();
    let retired = Events::new();
    let old = application(
        "old",
        declared.clone(),
        retired.clone(),
        move |_, context| {
            let request = context.request_context().unwrap();
            assert_eq!(request.capabilities, json!({"elicitation":{"form":{}}}));
            if request.request_state.is_none() {
                source.0.lock().unwrap().insert(
                    "old-state".into(),
                    Arc::new(context.generation_origin().unwrap().unwrap()),
                );
                Ok(Outcome::InputRequired(
                    request
                        .confirmation("Continue old work?", "old-state")
                        .unwrap(),
                ))
            } else {
                assert_eq!(
                    request.input_responses.as_ref().unwrap()["confirmation"]["action"],
                    "accept"
                );
                source.0.lock().unwrap().remove("old-state");
                Ok(text("old modern continuation"))
            }
        },
    );
    let frontend = Frontend::new(old, routes, 2, 32, 65536).unwrap();
    options.generations = Some(frontend.clone());
    let host = Host::start(
        Script::new(|_, _| panic!("resident handler executed modern work")),
        options,
    );
    let metadata = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{}}}});
    host.send(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"acme_change","arguments":{},"_meta":metadata}}));
    assert_eq!(host.recv()["result"]["requestState"], "old-state");
    frontend
        .replace(|| {
            Ok(application(
                "new",
                declared,
                retired.clone(),
                |_, context| {
                    assert_eq!(context.request_context().unwrap().capabilities, json!({}));
                    Ok(text("new modern handler"))
                },
            ))
        })
        .unwrap();
    host.send(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"acme_echo","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}));
    assert_eq!(result_text(&host.recv()), "new modern handler");
    host.send(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"acme_change","arguments":{},"requestState":"old-state","inputResponses":{"confirmation":{"action":"accept"}},"_meta":metadata}}));
    assert_eq!(result_text(&host.recv()), "old modern continuation");
    reap(&frontend, 1);
    assert!(host.finish().0.is_ok());
}

#[test]
fn old_source_withdrawal_reaches_the_retained_elicitation_proxy() {
    use canonic_mcp_kit::{
        elicitation::{Form, Request as Question},
        stdio::Elicit,
    };
    let options = options();
    let declared = contract(&options);
    let retired = Events::new();
    let closed = Arc::new(AtomicBool::new(false));
    let source = closed.clone();
    let old = application("old", declared.clone(), retired.clone(), move |_, _| {
        let question = Question::form(
            "Old input?",
            Form::new(json!({"type":"object","properties":{}})).unwrap(),
        )
        .unwrap();
        Ok(Outcome::Elicit(
            Elicit::new(question, |answer, _| text(&format!("{answer:?}")))
                .until_source_closes(source.clone()),
        ))
    });
    let frontend = Frontend::new(old, Arc::new(Routes::default()), 2, 32, 65536).unwrap();
    let host = host(
        frontend.clone(),
        options,
        json!({"elicitation":{"form":{}}}),
    );
    host.call(1, "acme_change", json!({}));
    let question = host.recv();
    frontend
        .replace(|| {
            Ok(application("new", declared, retired, |_, _| {
                Ok(text("new"))
            }))
        })
        .unwrap();
    closed.store(true, Ordering::Release);
    assert_eq!(host.recv()["params"]["requestId"], question["id"]);
    assert_eq!(result_text(&host.recv()), "Unavailable");
    reap(&frontend, 1);
    host.call(2, "acme_echo", json!({}));
    assert_eq!(result_text(&host.recv()), "new");
    assert!(host.finish().0.is_ok());
}
