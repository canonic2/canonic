use canonic_workflow_kit_engine::{
    Action, Completion, Dispatch, FailureKind, Map, Value, Workflow,
};
use canonic_workflow_kit_runner::{Error, Host, Outcome, Runner, Work};
use serde_json::json;
use std::time::Duration;
use tokio::{sync::watch, time::Instant};

#[derive(Default)]
struct Fixture {
    stop: bool,
    dispatched: Vec<String>,
    settled: Vec<String>,
}

impl Host for Fixture {
    type Job = (String, Completion);
    type Error = &'static str;

    fn exclusive(&self, action: &Action) -> bool {
        matches!(action, Action::Review(_))
    }

    async fn dispatch(
        &mut self,
        request: Dispatch,
        deadline: Option<Instant>,
        mut cancelled: watch::Receiver<bool>,
    ) -> Result<Work<Self::Job>, Self::Error> {
        self.dispatched.push(request.step.clone());
        let step = request.step;
        let (delay, answer) = match request.action {
            Action::Approve(_) => {
                assert!(deadline.is_none());
                if self.stop {
                    return Ok(Work::Stop);
                }
                (90_000, Completion::Approved)
            }
            Action::Review(_) => return Ok(Work::Complete(Completion::Success(json!(true)))),
            Action::Run { argv, .. } => {
                assert!(deadline.is_some());
                match argv[0].as_str() {
                    "reject" => return Err("refused"),
                    "hang" => return std::future::pending().await,
                    "fail" => (
                        5,
                        Completion::Failure(FailureKind::Unknown, "lost receipt".into()),
                    ),
                    "retry" if request.attempt == 1 => {
                        return Ok(Work::Complete(Completion::Failure(
                            FailureKind::Transient,
                            "offline".into(),
                        )));
                    }
                    delay => (delay.parse().unwrap_or(1), Completion::Success(json!(step))),
                }
            }
            _ => return Err("unsupported"),
        };
        Ok(Work::Pending(Box::pin(async move {
            tokio::select! {
                biased;
                _ = cancelled.changed() => {
                    if step == "cleanup" { tokio::time::sleep(Duration::from_millis(100)).await; }
                    (step, Completion::Failure(FailureKind::Cancelled, String::new()))
                },
                () = tokio::time::sleep(Duration::from_millis(delay)) => (step, answer),
            }
        })))
    }

    fn finish(&mut self, _: usize, (step, result): Self::Job) -> Result<Completion, Self::Error> {
        self.settled.push(step);
        Ok(result)
    }

    fn exposes_secret(&self, result: &Value) -> bool {
        result == "leak"
    }
}

fn plan(steps: &str) -> Workflow {
    Workflow::parse(&format!("version: 1\nsteps:\n{steps}")).expect("valid fixture")
}

async fn execute(steps: &str, host: &mut Fixture) -> Result<Outcome, Error<&'static str>> {
    let flow = plan(steps);
    let run = flow.start(Map::new(), flow.required()).expect("granted");
    Runner::default().run(run, host).await
}

#[tokio::test(start_paused = true)]
async fn tickets_match_out_of_order_and_barriers_settle_writers() {
    let mut host = Fixture::default();
    let result = execute(
        r"  - id: group
    parallel:
      - [{id: slow, run: ['50']}]
      - [{id: fast, run: ['10']}]
      - [{id: barrier, review: Check}]",
        &mut host,
    )
    .await
    .expect("complete");
    assert_eq!(host.settled, ["fast", "slow"]);
    assert_eq!(result, Outcome::Complete(json!(["slow", "fast", true])));
}

#[tokio::test(start_paused = true)]
async fn a_result_with_a_secret_fails_its_step_before_another_step_can_use_it() {
    let mut host = Fixture::default();
    let result = execute(
        r"  - {id: leak, run: ['1']}
  - {id: next, run: ['1']}",
        &mut host,
    )
    .await;
    assert!(
        matches!(result, Err(Error::Step(e)) if e.step == "leak" && e.message.contains("contains a secret"))
    );
    assert_eq!(host.dispatched, ["leak"]);
}

#[tokio::test(start_paused = true)]
async fn approval_can_stop_or_wait_while_other_steps_make_progress() {
    let steps = r"  - id: group
    parallel:
      - [{id: ask, approve: Continue}]
      - [{id: wait, wait_ms: 10}, {id: read, run: ['5']}]";
    let mut host = Fixture::default();
    assert_eq!(
        execute(steps, &mut host).await.expect("approved"),
        Outcome::Complete(json!([true, "read"]))
    );
    assert_eq!(host.settled, ["read", "ask"]);
    let mut stop = Fixture {
        stop: true,
        ..Fixture::default()
    };
    assert_eq!(
        execute(steps, &mut stop).await.expect("stopped"),
        Outcome::Stopped
    );
    assert_eq!(stop.dispatched, ["ask"]);
}

#[tokio::test(start_paused = true)]
async fn deadline_during_exclusive_wait_cancels_the_writer_before_review() {
    let mut host = Fixture::default();
    let start = Instant::now();
    let result = execute(
        r"  - id: group
    parallel:
      - [{id: slow, run: ['500'], timeout_ms: 20}]
      - [{id: check, review: Look}]",
        &mut host,
    )
    .await;
    assert!(
        matches!(result, Err(Error::Step(e)) if e.kind == FailureKind::TimedOut && e.step == "slow" && e.message.contains("effect may have occurred"))
    );
    assert_eq!(start.elapsed(), Duration::from_millis(20));
    assert_eq!(host.dispatched, ["slow"]);
    assert_eq!(host.settled, ["slow"]);
}

#[tokio::test(start_paused = true)]
async fn retry_waits_and_an_unknown_effect_stops_siblings_without_retry() {
    let mut host = Fixture::default();
    let start = Instant::now();
    let result = execute(
        r"  - {id: once, run: [retry], retry: {attempts: 2, delay_ms: 50}}
  - id: group
    parallel:
      - [{id: slow, run: ['500']}]
      - [{id: uncertain, run: [fail]}]",
        &mut host,
    )
    .await;
    assert!(matches!(result, Err(Error::Step(e)) if e.kind == FailureKind::Unknown));
    assert_eq!(host.dispatched, ["once", "once", "slow", "uncertain"]);
    assert_eq!(host.settled, ["once", "uncertain", "slow"]);
    assert_eq!(start.elapsed(), Duration::from_millis(56));
}

#[tokio::test(start_paused = true)]
async fn admission_error_drains_even_a_job_that_has_not_started() {
    let mut host = Fixture::default();
    let result = execute(
        r"  - id: group
    parallel:
      - [{id: queued, run: ['20']}]
      - [{id: denied, run: [reject]}]",
        &mut host,
    )
    .await;
    assert!(matches!(result, Err(Error::Host("refused"))));
    assert_eq!(host.settled, ["queued"]);
}

#[tokio::test(start_paused = true)]
async fn outer_timeout_still_allows_cleanup_and_prevents_reuse() {
    let mut host = Fixture::default();
    let plan = plan("  - {id: long, run: ['500']}");
    let start = || plan.start(Map::new(), plan.required()).expect("granted");
    let mut runner = Runner::default();
    assert!(
        tokio::time::timeout(Duration::from_millis(10), runner.run(start(), &mut host))
            .await
            .is_err()
    );
    runner
        .cancel(|line, job| {
            assert!(matches!(
                host.finish(line, job),
                Ok(Completion::Failure(FailureKind::Cancelled, _))
            ));
        })
        .await;
    assert_eq!(host.settled, ["long"]);
    assert!(matches!(
        runner.run(start(), &mut host).await,
        Err(Error::AlreadyStarted)
    ));
}
#[tokio::test(start_paused = true)]
async fn inline_dispatch_respects_the_engine_deadline() {
    let mut host = Fixture::default();
    let result = execute(
        "  - {id: start, run: [hang], timeout_ms: 15}\n  - {id: next, run: [reject]}",
        &mut host,
    )
    .await;
    assert!(
        matches!(result, Err(Error::Step(e)) if e.kind == FailureKind::TimedOut && e.step == "start" && e.message.contains("effect may have occurred"))
    );
    assert_eq!(host.dispatched, ["start"]);
}
#[tokio::test(start_paused = true)]
async fn a_parked_question_does_not_hold_exclusive_resources() {
    let mut host = Fixture::default();
    let result = execute(
        r"  - id: batch
    parallel:
      - [{id: ask, approve: Proceed}]
      - [{id: inspect, review: Check, timeout_ms: 20}]",
        &mut host,
    )
    .await
    .expect("approved");
    assert_eq!(result, Outcome::Complete(json!([true, true])));
    assert_eq!(host.dispatched, ["ask", "inspect"]);
}

#[tokio::test(start_paused = true)]
async fn slow_cleanup_outside_the_goal_timeout_preserves_the_primary_failure() {
    let mut host = Fixture::default();
    let flow = plan(
        r"  - id: group
    parallel:
      - [{id: cleanup, run: ['500']}]
      - [{id: original, run: [fail]}]",
    );
    let run = flow.start(Map::new(), flow.required()).expect("granted");
    let mut runner = Runner::default();
    let start = Instant::now();
    let result = tokio::time::timeout(Duration::from_millis(20), runner.drive(run, &mut host))
        .await
        .expect("failure before deadline");
    runner.cancel(|line, job| host.cancelled(line, job)).await;
    assert!(
        matches!(result, Err(Error::Step(e)) if e.step == "original" && e.message == "lost receipt")
    );
    assert_eq!(host.settled, ["original", "cleanup"]);
    assert!(start.elapsed() >= Duration::from_millis(100));
}
#[tokio::test(start_paused = true)]
async fn a_step_expiring_before_dispatch_has_no_effect() {
    let mut host = Fixture::default();
    let result = execute(
        r"  - id: group
    parallel:
      - [{id: slow, run: ['500']}]
      - [{id: queued, review: Check, timeout_ms: 20}]",
        &mut host,
    )
    .await;
    assert!(
        matches!(result, Err(Error::Step(e)) if e.step == "queued" && e.message.contains("before dispatch"))
    );
    assert_eq!(host.dispatched, ["slow"]);
}
