#![cfg(all(feature = "opencode", feature = "sessions"))]
use canonic_agent_kit::{
    opencode::{
        approval::{Check, Context, Grants, Queue, Request as ReviewRequest, Review},
        compaction::{
            Action, Binding, Engine, Exchange, Policy, Replacement, Strategy, Usage, Window,
        },
        config::{Layer, Settings},
        definitions::{Effect, Resource},
        execution::{
            Admission, Batch, Checkpoint, Error, Generation, Input, Next, Schedule, Stop, Verdict,
        },
        policy::Source,
        roles::{Role, Step},
    },
    sessions::inference::{Format, History, Request, Tool, proxy::Route},
};
use serde_json::{Value, json};

fn role(limit: u64) -> Role<'static> {
    Role {
        model: None,
        system: None,
        steps: Some(limit),
        request: None,
    }
}

fn read(schema: &Value) -> Tool<'_> {
    Tool {
        name: "read",
        description: "Read item",
        schema,
    }
}

fn request(format: Format) -> Request {
    Request::new(
        format,
        "small",
        None,
        "question",
        64,
        &[read(&json!({"type":"object"}))],
    )
    .expect("fixture")
}

fn calls(second: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"role":"assistant","content":[
        {"type":"tool_use","id":"a","name":"read","input":{"item":"alpha"}},
        {"type":"tool_use","id":"b","name":second,"input":{"item":"beta"}}
    ],"stop_reason":"tool_use","usage":{"output_tokens":2}}))
    .expect("fixture")
}

fn tools() -> Batch {
    let turn = Generation::start(&role(2), request(Format::Messages)).expect("fixture");
    let Next::Review(batch) = turn.receive(&calls("read")).expect("fixture") else {
        panic!("review")
    };
    batch
}

#[test]
fn a_verifier_can_supply_its_own_followup_without_replenishing_tools() {
    use std::time::{Duration, Instant};
    let minute = Duration::from_mins(1);
    let mut schedule = Schedule::until(Instant::now() + minute, [minute, minute]);
    let mut sent = 0;
    let mut observed = Vec::new();
    let generation = Generation::start(&role(2), request(Format::Messages)).unwrap();
    let result = generation
        .run_verified(
            &mut schedule,
            |timing, mode, input| {
                sent += 1;
                assert!(timing.remaining.is_some());
                assert!(input.body().get("system").is_none());
                if sent == 1 {
                    assert_eq!(timing.reminders, [minute]);
                    assert_eq!(mode, Step::Tools);
                    assert_eq!(input.body()["messages"][0]["content"], "question");
                } else {
                    assert_eq!(timing.reminders, [] as [Duration; 0]);
                    assert_eq!(mode, Step::FinalText);
                    assert!(input.body().get("tools").is_none());
                    assert_eq!(
                        input.body()["messages"][0]["content"],
                        "Verify the changed files"
                    );
                }
                let text = if sent == 1 { "unverified" } else { "complete" };
                Ok(
                    json!({"role":"assistant","content":[{"type":"text","text":text}],
                "stop_reason":"end_turn"})
                    .to_string()
                    .into_bytes(),
                )
            },
            |step| {
                observed.push(step.text.clone());
                Ok(())
            },
            |_| -> Result<(), Error> { panic!("no tool requested") },
            |()| panic!("no execution"),
            |step| {
                if step.text == "complete" {
                    return Ok(Verdict::Verified("host evidence"));
                }
                let followup = Request::new(
                    Format::Messages,
                    "small",
                    None,
                    "Verify the changed files",
                    64,
                    &[read(&json!({"type":"object"}))],
                )
                .unwrap();
                Ok(Verdict::Continue(Box::new(followup)))
            },
        )
        .unwrap();
    assert_eq!(sent, 2);
    assert_eq!(observed, ["unverified", "complete"]);
    assert_eq!(result.evidence, Some("host evidence"));
    assert!(matches!(result.stop, Stop::Provider(step) if step.text == "complete"));
}

#[test]
fn scheduled_notices_fire_once_and_expiration_prevents_dispatch() {
    use std::time::{Duration, Instant};
    let base = Instant::now();
    let seconds = Duration::from_secs;
    let mut timer = Schedule::until(base + seconds(45), [seconds(10), seconds(20), seconds(10)]);
    assert_eq!(timer.tick(base).unwrap().reminders, [] as [Duration; 0]);
    assert_eq!(
        timer.tick(base + seconds(35)).unwrap().reminders,
        [seconds(20), seconds(10)]
    );
    assert_eq!(
        timer.tick(base + seconds(36)).unwrap().reminders,
        [] as [Duration; 0]
    );
    assert!(matches!(
        timer.tick(base + seconds(45)),
        Err(Error::Expired)
    ));
    let generation = Generation::start(&role(1), request(Format::Messages)).unwrap();
    let result = generation.run_verified(
        &mut Schedule::until(base, []),
        |_, _, _| panic!("expired"),
        |_| panic!("no observations"),
        |_| -> Result<(), Error> { panic!("no review") },
        |()| panic!("no execution"),
        |_| Ok(Verdict::<()>::Stop),
    );
    assert!(matches!(result, Err(Error::Expired)));
}

#[test]
fn a_verification_request_cannot_revive_an_exhausted_turn() {
    let mut sends = 0;
    let result = Generation::start(&role(1), request(Format::Messages)).unwrap()
        .run_verified(
            &mut Schedule::default(),
            |timing, mode, _| {
                sends += 1;
                assert!(timing.remaining.is_none());
                assert_eq!(mode, Step::FinalText);
                Ok(br#"{"role":"assistant","content":[{"type":"text","text":"partial"}],"stop_reason":"max_tokens"}"#.to_vec())
            },
            |_| Ok(()),
            |_| -> Result<(), Error> { panic!("no review") },
            |()| panic!("no execution"),
            |_| Ok(Verdict::<()>::Continue(Box::new(request(Format::Messages)))),
        );
    assert!(matches!(result, Err(Error::Limit)));
    assert_eq!(sends, 1);
}

#[test]
fn a_streamed_candidate_can_be_checked_but_cannot_reset_the_step_budget() {
    let mut stream = Generation::start(&role(1), request(Format::Responses))
        .unwrap()
        .stream();
    let event = json!({"type":"response.completed","response":{"status":"completed",
        "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"candidate"}]}]}});
    stream
        .feed(format!("data: {event}\n\n").as_bytes(), |_| {})
        .unwrap();
    let Checkpoint::Candidate(answer) = stream.finish_for_review().unwrap() else {
        panic!("provider output")
    };
    assert_eq!(answer.step().text, "candidate");
    assert!(matches!(
        answer.resume(request(Format::Responses)),
        Err(Error::Limit)
    ));
}

#[test]
fn synchronous_loop_preserves_private_usage_and_omits_functions_on_the_final_step() {
    let mut sends = 0;
    let mut observed = Vec::new();
    let generation = Generation::start(&role(2), request(Format::Messages)).unwrap();
    let outcome = generation
        .run(
            |mode, request| {
                sends += 1;
                let body = request.body();
                assert!(body.get("system").is_none());
                assert_eq!(body["messages"][0]["content"], "question");
                if sends == 1 {
                    assert_eq!(mode, Step::Tools);
                    assert_eq!(body["tools"][0]["name"], "read");
                    return Ok(calls("read"));
                }
                assert_eq!(sends, 2);
                assert_eq!(mode, Step::FinalText);
                assert!(body.get("tools").is_none());
                assert_eq!(body["messages"][2]["content"][1]["content"], "read beta");
                Ok(
                    json!({"role":"assistant","content":[{"type":"text","text":"done"}],
            "stop_reason":"end_turn","usage":{"output_tokens":3}})
                    .to_string()
                    .into_bytes(),
                )
            },
            |step| {
                observed.push(step.usage.as_ref().unwrap()["output_tokens"].clone());
                Ok(())
            },
            |call| {
                call.arguments["item"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(Error::Declined)
            },
            |name| Ok(format!("read {name}")),
        )
        .unwrap();
    let Stop::Provider(result) = outcome else {
        panic!("local reply")
    };
    assert_eq!(result.text, "done");
    assert_eq!(observed, [json!(2), json!(3)]);
}

#[test]
fn late_receipts_do_not_match_reused_provider_ids_and_results_keep_native_order() {
    let (mut pending, mut work) = tools().review(|call| Ok(call.id.clone().unwrap())).unwrap();
    let (_, mut old) = tools().review(|_| Ok(())).unwrap();
    assert_eq!(
        pending.accept(old.pop().unwrap().0, "late".into()),
        Err(Error::Stale)
    );
    let (second, name) = work.pop().unwrap();
    assert_eq!(second.index(), 1);
    pending.accept(second, name).unwrap();
    assert_eq!(pending.outstanding().collect::<Vec<_>>(), [0]);
    let (first, name) = work.pop().unwrap();
    pending.accept(first, name).unwrap();
    let next = pending.resume().unwrap();
    let results = &next.request().body()["messages"][2]["content"];
    assert_eq!(results[0]["content"], "a");
    assert_eq!(results[1]["tool_use_id"], "b");
    assert_eq!(results[1]["content"], "b");
    assert!(matches!(next.receive(&calls("read")), Err(Error::Response)));
    let (incomplete, _) = tools().review(|_| Ok(())).unwrap();
    assert!(matches!(incomplete.resume(), Err(Error::Unconfirmed)));
}

#[test]
fn proxy_hands_off_mixed_calls_without_running_the_host_subset() {
    let route = Route {
        alias: "client",
        model: "small",
        format: Format::Messages,
        max_output: 128,
    };
    let source = json!({"model":"client","max_tokens":64,"system":"product only",
        "messages":[{"role":"user","content":"question"}],
        "tools":[{"name":"clientLookup","input_schema":{"type":"object"}}]});
    let delivery = route
        .decode(
            source.to_string().as_bytes(),
            &[read(&json!({"type":"object"}))],
        )
        .unwrap();
    let outcome = Generation::start(&role(3), delivery.request)
        .unwrap()
        .run(
            |_, request| {
                assert_eq!(request.body()["system"], "product only");
                Ok(calls("clientLookup"))
            },
            |_| Ok(()),
            |_| -> Result<(), Error> { panic!("mixed batch") },
            |()| panic!("no local dispatch"),
        )
        .unwrap();
    let Stop::Client(step) = outcome else {
        panic!("expected client handoff")
    };
    assert_eq!(step.calls().len(), 2);
    assert!(step.host_tool("read"));
    assert!(!step.host_tool("clientLookup"));
}

#[test]
fn a_denial_in_the_review_queue_prevents_the_entire_batch() {
    let rules = json!({"permissions":[
        {"action":"read","resource":"*","effect":"allow"},
        {"action":"read","resource":"beta","effect":"deny"}
    ]});
    let settings =
        Settings::with_builtin_roles([Layer::parse(Source::Global, &rules.to_string()).unwrap()])
            .unwrap();
    let context = Context {
        settings: &settings,
        home: "/home",
        fallback: Effect::Deny,
    };
    let mut queue = Queue::open("project", Grants::new("project").unwrap()).unwrap();
    let mut accepted = 0;
    let result = Generation::start(&role(2), request(Format::Messages))
        .unwrap()
        .run(
            |_, _| Ok(calls("read")),
            |_| Ok(()),
            |call| {
                let item = match call.arguments["item"].as_str() {
                    Some("alpha") => "alpha",
                    Some("beta") => "beta",
                    _ => return Err(Error::Declined),
                };
                let check = Check {
                    action: "read",
                    resource: Resource::Literal(item),
                    remember: None,
                };
                let approval = ReviewRequest {
                    session: "test",
                    agent: "build",
                    checks: vec![check],
                };
                if matches!(queue.review(&context, approval), Ok(Review::Allow)) {
                    accepted += 1;
                    Ok(item)
                } else {
                    Err(Error::Declined)
                }
            },
            |_| panic!("no execution"),
        );
    assert_eq!(accepted, 1);
    assert!(matches!(result, Err(Error::Declined)));
}

#[test]
fn an_uncertain_effect_never_prompts_a_retry_or_sends_a_partial_result() {
    let mut sends = 0;
    let mut effects = Vec::new();
    let result = Generation::start(&role(3), request(Format::Messages))
        .unwrap()
        .run(
            |_, _| {
                sends += 1;
                Ok(calls("read"))
            },
            |_| Ok(()),
            |call| Ok(call.id.clone().unwrap()),
            |id| {
                effects.push(id.clone());
                if id == "b" {
                    Err(Error::Unconfirmed)
                } else {
                    Ok(id)
                }
            },
        );
    assert_eq!(effects, ["a", "b"]);
    assert_eq!(sends, 1);
    assert!(matches!(result, Err(Error::Unconfirmed)));
}

#[test]
fn a_failed_stream_cannot_release_an_earlier_call() {
    let events = json!({"type":"response.completed","response":{"status":"completed",
        "output":[{"type":"function_call","name":"read","call_id":"a","arguments":"{}"}]}});
    let frame = format!("data: {events}\n\n");
    let stream = || {
        Generation::start(&role(2), request(Format::Responses))
            .unwrap()
            .stream()
    };
    let mut ok = stream();
    assert_eq!(ok.body().unwrap()["stream"], true);
    for byte in frame.bytes() {
        ok.feed(&[byte], |_| {}).unwrap();
    }
    assert!(matches!(ok.finish(), Ok(Next::Review(_))));
    let mut failed = stream();
    failed.feed(frame.as_bytes(), |_| {}).unwrap();
    assert!(failed.feed(b"event: error\ndata: {}\n\n", |_| {}).is_err());
    assert!(failed.body().is_none());
    assert!(matches!(failed.finish(), Err(Error::Response)));
}

#[test]
fn text_only_removes_native_tool_controls_without_changing_other_options() {
    for (format, fields) in [
        (Format::Messages, json!({"tool_choice":{"type":"any"}})),
        (
            Format::ChatCompletions,
            json!({"tool_choice":"required", "parallel_tool_calls":true}),
        ),
        (
            Format::Responses,
            json!({"tool_choice":"required", "parallel_tool_calls":false}),
        ),
        (
            Format::GenerateContent,
            json!({"toolConfig":{"functionCallingConfig":{"mode":"ANY"}}}),
        ),
    ] {
        let base = request(format);
        let mut expected = base.body().clone();
        expected.as_object_mut().unwrap().remove("tools");
        let next = Generation::start(&role(1), base.with_options(fields).unwrap()).unwrap();
        assert_eq!(next.request().body(), &expected);
        assert_eq!(next.mode(), Step::FinalText);
    }
}

#[test]
fn overflow_rebuilds_the_same_step_once_without_compacting_pending_input() {
    let mut engine = Engine::new("scope".into()).unwrap();
    engine
        .record(Exchange {
            id: "old".into(),
            tokens: 30,
            body: json!("prior"),
            reduced: None,
        })
        .unwrap();
    let route = Binding {
        provider: "local".into(),
        model: "small".into(),
        scope: "scope".into(),
    };
    let policy = Policy::preset().with_reserve(10);
    let mut usage = Usage {
        route: &route,
        strategy: Strategy::Summary,
        window: Window {
            input: Some(100),
            context: Some(100),
        },
        total: 50,
        fixed: 20,
    };
    let input = Input::new(&role(1), route.clone(), "turn".into()).unwrap();
    let Admission::Ready(first) = input
        .plan(&mut engine, &policy, &usage, |_, context| {
            assert_eq!(context.messages, [&json!("prior")]);
            Ok(request(Format::Messages))
        })
        .unwrap()
    else {
        panic!("ready")
    };
    let pending = first.rejected(&mut engine, &policy).unwrap();
    let Admission::Hold(pending, Action::Prepare(job)) = pending
        .plan(&mut engine, &policy, &usage, |_, _| panic!())
        .unwrap()
    else {
        panic!("summary")
    };
    assert_eq!(job.messages(), &[json!("prior")]);
    engine
        .complete(&job, Replacement::Summary("short".into()))
        .unwrap();
    let Admission::Hold(
        pending,
        Action::Applied {
            recovering: true, ..
        },
    ) = pending
        .plan(&mut engine, &policy, &usage, |_, _| panic!())
        .unwrap()
    else {
        panic!("applied")
    };
    usage.total = 25;
    let Admission::Ready(retry) = pending
        .plan(&mut engine, &policy, &usage, |mode, context| {
            assert_eq!(mode, Step::FinalText);
            let Some(Replacement::Summary(text)) = context.checkpoint else {
                panic!("checkpoint")
            };
            request(Format::Messages)
                .with_history([History::Assistant(text)])
                .map_err(|_| Error::Request)
        })
        .unwrap()
    else {
        panic!("retry")
    };
    assert_eq!(retry.request().body()["messages"][0]["content"], "short");
    assert!(retry.request().body().get("tools").is_none());
    assert!(retry.rejected(&mut engine, &policy).is_err());
}
