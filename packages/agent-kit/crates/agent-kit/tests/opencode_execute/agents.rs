use super::*;
use canonic_agent_kit::opencode::{
    tools::execute::agents::{Attempt, Backend, Failure},
    workers::{self, Operation, Request},
};
use serde_json::Value;

#[derive(Default)]
struct Service {
    batches: Vec<Vec<String>>,
    attempts: Vec<(usize, u8, u8)>,
    cleanup: usize,
    fail_cleanup: bool,
}

impl Service {
    fn respond(&mut self, attempt: Attempt<'_>) -> Result<Value, Failure> {
        let call = attempt.request;
        let prompt = call.prompt.as_deref().unwrap_or_default();
        self.attempts
            .push((attempt.id, attempt.retry, attempt.correction));
        match call.operation {
            Operation::Start => Ok(json!(format!("ses_{}", attempt.id))),
            Operation::Stop | Operation::Close => Ok(Value::Null),
            Operation::Jobs => Ok(json!([])),
            _ => match prompt {
                "length" | "content-filter" => attempt.generation(
                    &json!({"finish":{"reason":prompt},"text":"undeliverable","output":{"value":2}}),true
                ),
                "blank" => Ok(json!("  ")),
                "empty" | "error" if attempt.retry == 0 => {
                    let reason = if prompt=="empty" { "stop" } else { "error" };
                    attempt.generation(&json!({"finish":{"reason":reason},"text":" "}),true)
                }
                "empty" | "error" => attempt.generation(&json!({"finish":{"reason":"stop"},"text":"ok"}),false),
                "generated" => attempt.generation(&json!({"finish":{"reason":"tool-calls"},"output":{"value":7}}),false),
                "limit" => Err(Failure::Limit),
                "failed" => Err(Failure::Failed),
                "retry" if attempt.retry == 0 => Err(Failure::Retryable),
                "correct" if attempt.correction == 1 => Ok(json!({"value":[17,23]})),
                "fix" if attempt.correction == 2 => {
                    assert_eq!(call.system.as_deref(), Some("given"));
                    assert_eq!(call.model().expect("model").variant, Some("high"));
                    Ok(json!({"value":7}))
                }
                _ => Ok(json!(prompt)),
            },
        }
    }
}

impl Backend for Service {
    fn approve(&mut self, attempt: Attempt<'_>) -> bool {
        attempt.request.prompt.as_deref() != Some("private")
    }

    fn dispatch(
        &mut self,
        attempts: &[Attempt<'_>],
        deadline: Instant,
        cancel: &Cancel,
    ) -> Result<Vec<Result<Value, Failure>>, Error> {
        assert!(Instant::now() < deadline && !cancel.stopped());
        self.batches.push(
            attempts
                .iter()
                .map(|attempt| {
                    let req = attempt.request;
                    req.prompt
                        .clone()
                        .unwrap_or_else(|| format!("{:?}", req.operation))
                })
                .collect(),
        );
        Ok(attempts
            .iter()
            .map(|&attempt| self.respond(attempt))
            .collect())
    }

    fn finish(&mut self) -> Result<(), Error> {
        self.cleanup += 1;
        if self.fail_cleanup {
            return Err(Error::Backend);
        }
        Ok(())
    }
}

fn run(body: &str, backend: &mut Service) -> Result<Value, Error> {
    catalog(false).run_with_agents(
        body,
        &limits(),
        &Cancel::default(),
        &mut App::default(),
        backend,
    )
}

#[test]
fn generation_finish_reasons_control_retry_before_schema_repair() {
    for prompt in ["content-filter", "length", "blank"] {
        let mut backend = Service::default();
        let script = format!("return llm('{prompt}',{{retries:2}})");
        assert!(run(&script, &mut backend).is_err());
        assert_eq!(backend.attempts.len(), 1);
    }
    let mut backend = Service::default();
    assert!(
        run(
            "return llm('length',{schema:{type:'integer'},retries:2})",
            &mut backend
        )
        .is_err()
    );
    assert_eq!(backend.attempts.len(), 1);
    for prompt in ["empty", "error"] {
        let mut backend = Service::default();
        let script = format!("return llm('{prompt}',{{retries:1}})");
        assert_eq!(run(&script, &mut backend).unwrap(), json!("ok"));
        assert_eq!(backend.attempts.len(), 2);
    }
    let mut backend = Service::default();
    assert_eq!(
        run(
            "return llm('generated',{schema:{type:'integer'}})",
            &mut backend
        )
        .unwrap(),
        json!(7)
    );
}

#[test]
fn one_worker_is_fifo_while_other_workers_and_stateless_calls_can_overlap() {
    let mut service = Service::default();
    let out=run(r#"
        const [a,b]=await Promise.all([agent.start({agent:"general"}),agent.start()])
        const replies=await Promise.all([a.ask("first"),a.ask("second"),b.ask("separate"),llm("text")])
        const jobs=await a.jobs()
        await a.close()
        await a.close()
        const closed=await a.ask("later").catch(()=>"closed")
        return [a.id,b.id,jobs,closed,...replies]
    "#,&mut service).unwrap();
    assert_eq!(
        out,
        json!([
            "ses_1",
            "ses_2",
            [],
            "closed",
            "first",
            "second",
            "separate",
            "text"
        ])
    );
    assert_eq!(service.batches[1], ["first", "separate", "text"]);
    assert_eq!(service.batches[2], ["second"]);
    assert_eq!(service.batches.len(), 5);
    assert_eq!(service.cleanup, 1);
}

#[test]
fn stop_drops_queued_prompts_and_the_next_ask_reuses_the_worker() {
    let mut service = Service::default();
    let out = run(
        r#"
        const w=await agent.start()
        const waiting=w.ask("stale").catch(()=>"stopped")
        await w.stop()
        return [await waiting,await w.ask("fresh")]
    "#,
        &mut service,
    )
    .unwrap();
    assert_eq!(out, json!(["stopped", "fresh"]));
    assert_eq!(service.batches[1], ["Stop"]);
    assert_eq!(service.cleanup, 1);
}

#[test]
fn script_results_are_checked_before_disclosure_with_bounded_repair_and_retry() {
    let mut service = Service::default();
    let out = run(
        r#"
        const a=await agent("correct",{schema:{type:"array",items:{type:"integer"}}})
        const b=await llm("fix",{system:"given",model:"acme/small#high",schema:{type:"integer"}})
        const c=await agent("retry",{retries:1})
        const d=await agent("failed",{retries:3}).catch(()=>"rejected")
        return [a,b,c,d]
    "#,
        &mut service,
    )
    .unwrap();
    assert_eq!(out, json!([[17, 23], 7, "retry", "rejected"]));
    assert_eq!(
        service.attempts,
        [
            (1, 0, 0),
            (1, 0, 1),
            (2, 0, 0),
            (2, 0, 1),
            (2, 0, 2),
            (3, 0, 0),
            (3, 1, 0),
            (4, 0, 0)
        ]
    );
    let mut small = limits();
    small.calls = 1;
    assert_eq!(
        catalog(false).run_with_agents(
            "return llm('retry',{retries:1})",
            &small,
            &Cancel::default(),
            &mut App::default(),
            &mut service
        ),
        Err(Error::Limit)
    );
    assert_eq!(service.cleanup, 2);
}

#[test]
fn a_limit_prevents_new_generations_and_keeps_cleanup_available() {
    let mut service = Service::default();
    let out = run(
        r#"
        const worker=await agent.start()
        await llm("limit",{retries:3}).catch(()=>{})
        const results=await Promise.allSettled([worker.ask("late"),agent("more"),llm("no")])
        await worker.close()
        return results.map(item=>item.status)
    "#,
        &mut service,
    )
    .unwrap();
    assert_eq!(out, json!(["rejected", "rejected", "rejected"]));
    assert_eq!(service.batches.len(), 3);
    assert_eq!(service.batches[2], ["Close"]);
}

#[test]
fn disabled_malformed_and_denied_operations_never_reach_the_backend() {
    assert_eq!(
        catalog(false)
            .run(
                "return [typeof agent,typeof llm]",
                &limits(),
                &Cancel::default(),
                &mut App::default()
            )
            .unwrap(),
        json!(["undefined", "undefined"])
    );
    let mut service = Service::default();
    let out=run(r#"
        const denied=await Promise.allSettled([agent("private"),agent("x",{system:"x"}),llm("x",{retries:4}),agent.start({schema:{}}),llm(" ")])
        return denied.every(item=>item.status==="rejected")
    "#,&mut service).unwrap();
    assert_eq!(out, json!(true));
    assert_eq!(service.attempts.len(), 0);
    assert!(
        run(
            "await agent.start(); throw new Error('private')",
            &mut service
        )
        .is_err()
    );
    service.fail_cleanup = true;
    assert_eq!(run("return 5", &mut service), Err(Error::Backend));
    assert_eq!(service.cleanup, 3);
}

#[test]
fn worker_jobs_and_model_variants_are_scoped() {
    let rows = json!([
        {"kind":"shell","id":"a","sessionID":"ses_A","status":"running","command":"sample","time":{"started":2},"private":true},
        {"kind":"codemode","id":"b","sessionID":"ses_A","status":"running","time":{"started":4}},
        {"kind":"shell","id":"c","sessionID":"ses_B","status":"running"},
        {"kind":"shell","id":"d","sessionID":"ses_A","status":"done"}
    ]);
    let jobs = workers::jobs("ses_A", rows.as_array().unwrap(), "work").unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs[0].get("private").is_none());
    assert_eq!(jobs[1]["title"], "work");
    assert_eq!(
        workers::low_variant(None, &["none", "low", "minimal"]),
        Some("low")
    );
    assert_eq!(workers::low_variant(Some("high"), &["low"]), Some("high"));
    assert!(
        Request::parse(
            Operation::Ask,
            Some("ses_A"),
            Some("text"),
            &json!({"agent":"general"})
        )
        .is_err()
    );
}
