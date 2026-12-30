use super::{Phase, Request, Run, Source, Wait, binding, contract, first, json, open, validate};
use canonic_agent_kit::dispatch::runs::context::{Context, Contract, Filter, Prompt, Turn};

fn turn(ordinal: u64, phase: Phase, contract: Contract) -> Turn {
    Turn {
        run: Run {
            ordinal,
            phase,
            ..first()
        },
        fresh: false,
        message: ordinal * 10,
        contract,
    }
}

fn prompt(run: u64, position: u64, message: u64, schedule: Option<u64>) -> Prompt {
    Prompt {
        session: 7,
        run: Some(run),
        ordinal: position,
        message,
        scheduled_task: schedule,
    }
}

#[test]
fn a_scheduled_side_conversation_keeps_the_original_result_through_a_steering_restart() {
    let root = tempfile::tempdir().unwrap();
    let original = turn(2, Phase::Terminal, Contract::Pending);
    let request = Request::new(&binding(), original.run).unwrap();
    let mut writer = open(&root);
    writer
        .transaction(|db| request.register(db, &contract()))
        .unwrap();
    let mut side = turn(5, Phase::Terminal, Contract::None);
    side.fresh = true;
    let wake = turn(6, Phase::Active, Contract::None);
    let mut queued = turn(7, Phase::Queued, Contract::Pending);
    queued.fresh = true;
    let mut never = turn(4, Phase::CancelledBeforeStart, Contract::Pending);
    never.fresh = true;
    let mut earlier = turn(1, Phase::Terminal, Contract::None);
    earlier.fresh = true;
    let result = writer
        .transaction(|db| {
            let context = Context::new(7, [wake, side, earlier, original, queued, never])?;
            request.submit_from(
                db,
                &context,
                wake.run,
                |filters| {
                    assert_eq!(
                        filters,
                        [Filter {
                            run: 5,
                            message: 50
                        }]
                    );
                    Ok(vec![prompt(5, 2, 50, None), prompt(5, 1, 49, Some(42))])
                },
                json!({"color":"blue"}),
                validate,
            )
        })
        .unwrap();
    assert_eq!(result, original.run);
    let observed = open(&root).transaction(|db| request.wait(db)).unwrap();
    let Wait::Submitted { run, value } = observed else {
        panic!("missing result")
    };
    assert_eq!(run, 2);
    assert_eq!(value["color"], "blue");
}

#[test]
fn manual_reset_and_foreign_prompt_metadata_leave_the_request_open() {
    let root = tempfile::tempdir().unwrap();
    let original = turn(2, Phase::Terminal, Contract::Pending);
    let request = Request::new(&binding(), original.run).unwrap();
    let mut writer = open(&root);
    writer
        .transaction(|db| request.register(db, &contract()))
        .unwrap();
    let mut wake = turn(6, Phase::Waiting, Contract::None);
    wake.fresh = true;
    let context = Context::new(7, [original, wake]).unwrap();
    for prompts in [
        vec![prompt(6, 2, 60, Some(9)), prompt(6, 1, 59, None)],
        vec![Prompt {
            session: 8,
            ..prompt(6, 1, 60, Some(9))
        }],
        vec![prompt(6, 1, 59, Some(9)), prompt(6, 1, 60, Some(9))],
        vec![],
    ] {
        assert!(
            writer
                .transaction(|db| {
                    request.submit_from(
                        db,
                        &context,
                        wake.run,
                        |_| Ok(prompts),
                        json!({"color":"green"}),
                        |_, _| panic!("rejected before validation"),
                    )
                })
                .is_err()
        );
    }
    assert!(matches!(
        writer.transaction(|db| request.wait(db)).unwrap(),
        Wait::Pending(2)
    ));
}

#[test]
fn newest_started_request_wins_and_an_unrelated_observation_cannot_claim_it() {
    let root = tempfile::tempdir().unwrap();
    let original = turn(2, Phase::Terminal, Contract::Pending);
    let request = Request::new(&binding(), original.run).unwrap();
    let mut writer = open(&root);
    writer
        .transaction(|db| request.register(db, &contract()))
        .unwrap();
    let mut wake = turn(6, Phase::Active, Contract::Pending);
    let context = Context::new(7, [original, wake]).unwrap();
    assert_eq!(
        context
            .recipient(wake.run, |_| panic!("no history"))
            .unwrap(),
        wake.run
    );
    assert!(
        writer
            .transaction(|db| request.submit_from(
                db,
                &context,
                wake.run,
                |_| panic!("no history"),
                json!({"color":"red"}),
                validate
            ))
            .is_err()
    );
    let mut forged = original;
    forged.run.source = Source::Task(99);
    wake.contract = Contract::None;
    let wrong = Context::new(7, [forged, wake]).unwrap();
    assert!(
        writer
            .transaction(|db| request.submit_from(
                db,
                &wrong,
                wake.run,
                |_| panic!("no history"),
                json!({"color":"red"}),
                validate
            ))
            .is_err()
    );
    let closed = turn(4, Phase::Terminal, Contract::Closed);
    let blocked = Context::new(7, [wake, original, closed]).unwrap();
    assert!(
        blocked
            .recipient(wake.run, |_| panic!("no history"))
            .is_err()
    );
    assert!(Context::new(7, [wake, wake]).is_err());
    assert!(Context::new(8, [wake]).is_err());
}

#[test]
fn the_last_manual_reset_survives_a_later_scheduled_message_with_no_run_link() {
    let mut manual = turn(3, Phase::Terminal, Contract::None);
    manual.fresh = true;
    let mut side = turn(5, Phase::Active, Contract::None);
    side.fresh = true;
    let context = Context::new(7, [side, manual]).unwrap();
    assert_eq!(
        context
            .boundary(|filters| {
                assert_eq!(filters.len(), 2);
                Ok(vec![
                    prompt(3, 1, 30, None),
                    Prompt {
                        run: None,
                        ..prompt(5, 3, 50, Some(123))
                    },
                ])
            })
            .unwrap(),
        Some(3)
    );
    assert!(
        context
            .recipient(manual.run, |_| panic!("stale caller"))
            .is_err()
    );
}
