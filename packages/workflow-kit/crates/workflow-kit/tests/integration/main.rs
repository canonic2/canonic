//! Exercise documents through the API a host uses.
use canonic_workflow_kit::{
    Action, AgentSource, Capability, Completion, Dispatch, Event, FailureKind, Map, Run, RunError,
    Source, Target, Workflow,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

fn request(run: &mut Run<'_>, t: u64) -> Dispatch {
    match run.poll(t).expect("poll workflow for the next dispatch") {
        Event::Dispatch(d) => d,
        other => panic!("expected a dispatch, got {other:?}"),
    }
}

#[test]
fn sequential_iteration_reuses_the_current_lane() {
    let branches = ["[{id: batch,for_each: [1],as: n,do: [{id: item,run: [read]}]}]"; 32].join(",");
    let plan = Workflow::parse(&format!(
        "version: 1\nsteps: [{{id: all, parallel: [{branches}]}}]"
    ))
    .expect("parallel");
    let mut run = plan.start(Map::new(), plan.required()).expect("start");
    let tickets: Vec<_> = (0..32).map(|_| request(&mut run, 0).ticket).collect();
    for id in tickets {
        run.complete(id, 1, Completion::Success(json!(1)))
            .expect("receipt");
    }
    assert!(matches!(run.poll(2), Ok(Event::Complete(_))));
}

#[test]
fn preflight_and_two_hosts_share_one_plan() {
    let doc = Workflow::parse(include_str!("../../examples/reminders.yml")).unwrap();
    assert_eq!(doc.name(), "Prepare reminders");
    assert_eq!(doc.inputs()["threshold"].default, Some(json!(14)));
    assert_eq!(
        doc.required(),
        &BTreeSet::from([Capability::Mcp, Capability::Approve])
    );
    assert!(doc.start(Map::new(), &BTreeSet::new()).is_err());
    for threshold in [14, 30] {
        let mut run = doc
            .start(
                Map::from_iter([("threshold".into(), json!(threshold))]),
                &BTreeSet::from([Capability::Mcp, Capability::Approve]),
            )
            .unwrap();
        let fetch = request(&mut run, 0);
        assert!(fetch.line > 5);
        assert_eq!(fetch.step, "invoices");
        assert!(
            matches!(fetch.action,Action::Mcp{connection:Some(ref name),ref tool,..} if name=="billing" && tool=="list")
        );
        run.complete(
            fetch.ticket,
            1,
            Completion::Success(json!([{"days":20,"id":3},{"days":5,"id":1}])),
        )
        .unwrap();
        if threshold == 14 {
            let ask = request(&mut run, 1);
            assert_eq!(ask.action, Action::Approve("Prepare invoice 3?".into()));
            run.complete(ask.ticket, 2, Completion::Approved).unwrap();
        }
        let Event::Complete(output) = run.poll(2).unwrap() else {
            panic!("expected completion")
        };
        assert_eq!(
            output,
            if threshold == 14 {
                json!({"invoices":[3,null]})
            } else {
                json!({"invoices":[null,null]})
            }
        );
    }
}

#[test]
fn preflight_rejects_invalid_documents_before_dispatch() {
    for body in [
        "version: 1\npermissions: [mcp]\nsteps: [{id: x, mcp_start: [app]}]",
        "version: 1\npermissions: [node]\nsteps: [{id: x, interpreter: arbitrary, node: text}]",
        "version: 1\npermissions: [terminal]\nsteps: [{id: x, terminal: open}]",
        "version: 2\nsteps: [{id: x, set: true}]",
        "version: 1\nversion: 1\nsteps: [{id: x, set: false}]",
        "version: 1\nsteps: [{id: x, set: 1, set: 2}]",
        "version: 1\nsteps: [ &a {id: x, set: 1}, *a ]",
        "version: 1\nsteps: [{id: x, set: 1}]\n---\nversion: 1\nsteps: []",
        "version: 1\nsteps: [{id: x, run: [a], shell: b}]",
        "version: 1\nsteps: [{id: x, run: [a], wth: {}}]",
        "version: 1\nsteps: [{id: x, run: a}]",
        "version: 1\nsteps: [{id: x, run: ['']}]",
        "version: 1\nsteps: [{id: x, run: [acme], stdin: false}]",
        "version: 1\nsteps: [{id: x, run: [acme], env: {Name: one, NAME: two}}]",
        "version: 1\nsteps: [{id: x, python: text, with: '${{ inputs }} appended'}]",
        "version: 1\nsteps: [{id: x, file: a, contents: 21}]",
        "version: 1\nsteps: [{id: x, for_each: true, as: row, do: [{id: y, set: value}]}]",
        "version: 1\nsteps: [{id: x, set: 1}, {id: x, set: 2}]",
        "version: 1\nsteps: [{id: x, set: '${{ steps.x.result }}'}]",
        "version: 1\nsteps: [{id: x, set: '${{ inputs.missing }}'}]",
        "version: 1\nsteps: [{id: x, if: false, then: [{id: y, set: '${{ missing }}'}]}]",
        "version: 1\nsteps: [{id: x, file: ../outside, contents: bad}]",
        "version: 1\nsteps: [{id: x, node: {file: /absolute}}]",
        "version: 1\nsteps: [{id: x, mcp: unknown.tool}]",
        "version: 1\nsteps: [{id: x, approve: continue, on_error: continue}]",
        "version: 1\nsteps: [{id: x, run: [a], secret_env: {TOKEN: missing}}]",
        "version: 1\npermissions: []\nsteps: [{id: x, node: foo}]",
        "version: 1\nworkflows: {sub: {steps: [{id: y, call: sub}]}}\nsteps: [{id: x, call: sub}]",
        "version: 1\nsteps: [{id: x, agent: missing, prompt: Hi}]",
        "version: 1\nsteps: [{id: x, agent: {}}]",
        "version: 1\nsteps: [{id: x, agent: {}, prompt: ' '}]",
        "version: 1\nsteps: [{id: x, agent: {}, prompt: 'Hi ${{ inputs }}'}]",
        "version: 1\nsteps: [{id: x, agent: {skills: [a, a]}, prompt: Hi}]",
        "version: 1\nsteps: [{id: x, agent: {tools: [a, a]}, prompt: Hi}]",
        "version: 1\nsteps: [{id: x, agent: {file: ../a.md}, prompt: Hi}]",
        "version: 1\nsteps: [{id: x, agent: {}, prompt: Hi, with: text}]",
        "version: 1\npermissions: []\nsteps: [{id: x, agent: {}, prompt: Hi}]",
        "version: 1\nagents: {a: {model: ''}}\nsteps: [{id: x, set: 1}]",
        "version: 1\nsteps: [{id: x, set: 1, returns: integer, output: {type: integer}}]",
        "version: 1\nsteps: [{id: x, set: 1, output: {pattern: a}}]",
    ] {
        assert!(Workflow::parse(body).is_err(), "accepted {body}");
    }
}

#[test]
fn preflight_retains_typed_values_and_script_literals() {
    let workflow = Workflow::parse(
        r#"
version: 1
inputs:
  data: {type: object}
  count: {type: integer, default: 0}
secrets: [key]
steps:
  - id: validate
    assert: 'inputs.count == 0 && (true || inputs.data.unused)'
  - id: test
    node: |
      function main(input) { return "${{ inputs.count }}" }
    with:
      record: ${{ inputs.data }}
      value: 'n=${{ inputs.data["items"][0] }}'
    secret_env: {API_KEY: key}
    returns: integer
"#,
    )
    .unwrap();
    let args = workflow
        .arguments(&[("data".into(), r#"{"items":[7]}"#.into())].into())
        .unwrap();
    let mut run = workflow.start(args, workflow.required()).unwrap();
    let d = request(&mut run, 0);
    assert_eq!(d.secret_env["API_KEY"], "key");
    let Action::Script {
        source: canonic_workflow_kit::Source::Inline(text),
        input,
        ..
    } = d.action
    else {
        panic!()
    };
    assert!(text.contains("${{ inputs.count }}"));
    assert_eq!(input, json!({"record":{"items":[7]},"value":"n=7"}));
    run.complete(d.ticket, 1, Completion::Success(json!("7")))
        .unwrap();
    assert!(matches!(run.poll(1),Ok(Event::Failed(f)) if f.kind==FailureKind::Invalid));
}

#[test]
fn independent_branches_join_in_source_order_and_tickets_are_single_use() {
    let workflow = Workflow::parse(
        r"
version: 1
steps:
  - id: group
    parallel:
      - [{id: left, run: [one]}]
      - [{id: right, run: [two]}]
",
    )
    .unwrap();
    let mut run = workflow.start(Map::new(), workflow.required()).unwrap();
    let a = request(&mut run, 0);
    let b = request(&mut run, 0);
    assert_eq!(run.outstanding(), [a.ticket, b.ticket]);
    assert!(matches!(
        run.poll(0),
        Ok(Event::Waiting {
            until_ms: Some(60_000)
        })
    ));
    run.complete(b.ticket, 1, Completion::Success(json!(2)))
        .unwrap();
    assert_eq!(
        run.complete(b.ticket, u64::MAX, Completion::Success(json!(4))),
        Err(RunError::UnknownTicket)
    );
    assert_eq!(
        run.complete(a.ticket, 0, Completion::Success(json!(0))),
        Err(RunError::Time)
    );
    run.complete(a.ticket, 3, Completion::Success(json!(1)))
        .unwrap();
    assert!(matches!(run.poll(4),Ok(Event::Complete(v)) if v==json!([1,2])));
}

#[test]
fn action_policy_rejects_control_steps_and_records_only_known_failures() {
    for fields in [
        "timeout_ms: 1",
        "retry: {attempts: 2}",
        "on_error: continue",
    ] {
        let source = format!("version: 1\nsteps: [{{id: select, set: true, {fields}}}]");
        assert!(Workflow::parse(&source).is_err(), "accepted {fields}");
    }
    let flow = Workflow::parse(
        r"version: 1
steps:
  - id: check
    run: [inventory]
    returns: string
    on_error: continue
  - id: fallback
    if: '!steps.check.ok'
    then:
      - id: reason
        set: ${{ steps.check.error }}
",
    )
    .unwrap();
    let mut run = flow.start(Map::new(), flow.required()).unwrap();
    let check = request(&mut run, 10);
    assert_eq!(check.deadline_ms, Some(60_010));
    run.complete(
        check.ticket,
        20,
        Completion::Failure(FailureKind::Failed, "out of stock".into()),
    )
    .unwrap();
    assert!(matches!(run.poll(20),Ok(Event::Complete(v)) if v=="out of stock"));
}

#[test]
fn only_known_transient_failures_retry_and_uncertain_writes_stop() {
    let workflow = Workflow::parse(
        r"
version: 1
steps:
  - id: send
    run: [send]
    retry: {attempts: 3, delay_ms: 50, backoff: 2}
    on_error: continue
  - id: after
    set: ${{ steps.send.ok }}
",
    )
    .unwrap();
    let mut run = workflow.start(Map::new(), workflow.required()).unwrap();
    let a = request(&mut run, 0);
    run.complete(
        a.ticket,
        4,
        Completion::Failure(FailureKind::Transient, "busy".into()),
    )
    .unwrap();
    assert!(matches!(
        run.poll(10),
        Ok(Event::Waiting { until_ms: Some(54) })
    ));
    let b = request(&mut run, 54);
    assert_eq!(b.attempt, 2);
    run.complete(
        b.ticket,
        55,
        Completion::Failure(FailureKind::Unknown, "lost receipt".into()),
    )
    .unwrap();
    assert!(matches!(run.poll(55),Ok(Event::Failed(f)) if f.kind==FailureKind::Unknown));
    assert!(matches!(run.poll(56), Err(RunError::Finished)));
}

#[test]
fn a_live_approval_can_resume_much_later_with_a_fresh_execution_budget() {
    let plan = Workflow::parse(
        "version: 1\nsteps:\n  - {id: ok, approve: Proceed}\n  - {id: send, run: [send], timeout_ms: 50}",
    ).unwrap();
    let mut run = plan.start(Map::new(), plan.required()).unwrap();
    let ask = request(&mut run, 10);
    assert_eq!(ask.deadline_ms, None);
    let later = 86_400_000;
    assert!(matches!(
        run.poll(later),
        Ok(Event::Waiting { until_ms: None })
    ));
    run.complete(ask.ticket, later, Completion::Approved)
        .unwrap();
    let send = request(&mut run, later);
    assert_eq!(send.deadline_ms, Some(later + 50));
    assert!(matches!(run.poll(later + 49), Ok(Event::Waiting { .. })));
    assert_eq!(
        run.complete(send.ticket, later + 50, Completion::Success(json!(true))),
        Err(RunError::Finished)
    );
    assert!(
        matches!(run.poll(later + 50), Ok(Event::Failed(f)) if f.kind == FailureKind::TimedOut)
    );
}

#[test]
fn a_cancelled_or_denied_question_is_never_accepted() {
    let source = "version: 1\nsteps:\n  - {id: ok, approve: Proceed}\n  - {id: send, run: [send]}";
    for field in ["timeout_ms: 50", "retry: {attempts: 2}"] {
        assert!(Workflow::parse(&source.replace("Proceed", &format!("Proceed, {field}"))).is_err());
    }
    let workflow = Workflow::parse(source).unwrap();
    for kind in [FailureKind::Cancelled, FailureKind::Denied] {
        let mut run = workflow.start(Map::new(), workflow.required()).unwrap();
        let question = request(&mut run, 10);
        if kind == FailureKind::Cancelled {
            run.cancel();
        } else {
            run.complete(question.ticket, 20, Completion::Success(json!(true)))
                .unwrap();
        }
        assert_eq!(
            run.complete(question.ticket, 80_000, Completion::Approved),
            Err(RunError::Finished)
        );
        assert!(matches!(run.poll(80_000),Ok(Event::Failed(f)) if f.kind==kind));
    }
}

#[test]
fn waiting_for_approval_does_not_hide_another_branch_timer() {
    let plan = Workflow::parse(
        r"version: 1
steps:
  - id: group
    parallel:
      - [{id: ask, approve: Continue}]
      - [{id: wait, wait_ms: 10}, {id: read, run: [read]}]
",
    )
    .unwrap();
    let mut run = plan.start(Map::new(), plan.required()).unwrap();
    let ask = request(&mut run, 0);
    assert!(matches!(
        run.poll(0),
        Ok(Event::Waiting { until_ms: Some(10) })
    ));
    let read = request(&mut run, 10);
    run.complete(read.ticket, 20, Completion::Success(json!(3)))
        .unwrap();
    assert!(matches!(
        run.poll(90_000),
        Ok(Event::Waiting { until_ms: None })
    ));
    run.complete(ask.ticket, 90_001, Completion::Approved)
        .unwrap();
    assert!(matches!(run.poll(90_001),Ok(Event::Complete(v)) if v==json!([true,3])));
}

#[test]
fn local_calls_have_their_own_inputs_and_do_not_expose_inner_steps() {
    let doc = Workflow::parse(
        r"
version: 1
workflows:
  select:
    inputs: {record: {type: object}}
    steps:
      - id: inner
        set: ${{ inputs.record.value }}
steps:
  - id: inner
    set: [true, false]
  - id: outer
    call: select
    with:
      record:
        value: ${{ steps.inner.result[0] }}
outputs: [ '${{ steps.inner.result }}', '${{ steps.outer.result }}' ]
",
    )
    .unwrap();
    let mut run = doc.start(Map::new(), &BTreeSet::new()).unwrap();
    assert!(matches!(run.poll(0),Ok(Event::Complete(v)) if v==json!([[true,false],true])));
}

#[test]
fn an_agent_step_gives_the_host_a_closed_request_and_a_checked_result() {
    let plan = Workflow::parse(include_str!("../../examples/spending.yml")).unwrap();
    assert!(plan.required().contains(&Capability::Agent));
    let (
        _,
        Target::Agent {
            agent: admitted, ..
        },
    ) = &plan.targets()[0]
    else {
        panic!("expected an agent target");
    };
    let inputs = plan.arguments(&BTreeMap::new()).unwrap();
    assert!(plan.start(inputs.clone(), &BTreeSet::new()).is_err());

    let answer = json!({"labels":[{"id":"t1","category":"groceries"}]});
    for (result, valid) in [
        (answer.clone(), true),
        (json!({"labels":[{"id":"t1","category":"fun"}]}), false),
    ] {
        let mut run = plan.start(inputs.clone(), plan.required()).unwrap();
        let dispatch = request(&mut run, 0);
        assert_eq!(dispatch.deadline_ms, Some(300_000));
        let output = dispatch.output.expect("the host sees the output schema");
        assert_eq!(output.check(&result).is_ok(), valid);
        let Action::Agent {
            agent,
            prompt: Source::Inline(prompt),
            input,
        } = dispatch.action
        else {
            panic!("expected an agent request");
        };
        assert_eq!(&agent, admitted);
        let AgentSource::Inline(agent) = agent.as_ref() else {
            panic!("expected the agent's definition");
        };
        assert_eq!(agent.harness, None);
        assert_eq!(agent.tools, Vec::<String>::new());
        assert!(agent.instructions.starts_with("You categorize"));
        assert_eq!(prompt, "Give every transaction exactly one category.");
        assert_eq!(input["transactions"][0]["id"], "t1");
        run.complete(dispatch.ticket, 1, Completion::Success(result))
            .unwrap();
        if valid {
            let Action::Script { input, .. } = request(&mut run, 1).action else {
                panic!("expected the totals script");
            };
            assert_eq!(input["labels"], answer["labels"]);
        } else {
            assert!(
                matches!(run.poll(1), Ok(Event::Failed(f)) if f.kind == FailureKind::Invalid
                    && f.message.contains("result.labels[0].category"))
            );
        }
    }
}

#[test]
fn agents_and_prompts_can_come_from_files_or_the_step() {
    let plan = Workflow::parse(
        r"
version: 1
agents:
  reviewer: {file: agents/reviewer.md}
steps:
  - id: review
    agent: reviewer
    prompt: {file: prompts/review.md}
  - id: summarize
    agent: {harness: claude, model: sonnet, tools: [search]}
    prompt: Summarize these findings.
    with: {findings: '${{ steps.review.result }}'}
    returns: string
",
    )
    .unwrap();
    let targets: Vec<_> = plan.targets().iter().map(|(_, target)| target).collect();
    assert_eq!(
        *targets[0],
        Target::Agent {
            agent: AgentSource::File("agents/reviewer.md".into()).into(),
            prompt: Source::File("prompts/review.md".into()),
        }
    );
    let Target::Agent { agent, .. } = targets[1] else {
        panic!("expected an agent target");
    };
    let AgentSource::Inline(agent) = agent.as_ref() else {
        panic!("expected the inline agent");
    };
    assert_eq!(agent.harness.as_deref(), Some("claude"));
    assert_eq!(agent.tools, ["search"]);
}

#[test]
fn output_checks_the_result_of_any_step() {
    let plan = Workflow::parse(
        "version: 1\nsteps: [{id: x, set: {count: 0}, output: {properties: {count: {minimum: 1}}}}]",
    )
    .unwrap();
    let mut run = plan.start(Map::new(), plan.required()).unwrap();
    assert!(
        matches!(run.poll(0), Ok(Event::Failed(f)) if f.message.contains("result.count: number is too small"))
    );
}

#[test]
fn quoted_delimiters_and_escaped_markers_remain_data() {
    let plan = Workflow::parse(
        r#"
version: 1
inputs:
  record: {type: object}
steps:
  - id: label
    set: '${{ inputs.record["end}}key"] }}: ${{ "}}" }} $${{ literal }}'
  - id: checked
    assert: 'inputs.record["end}}key"] == "${{ text }}"'
outputs: ${{ steps.label.result }}
"#,
    )
    .unwrap();
    let inputs = Map::from_iter([("record".into(), json!({"end}}key":"${{ text }}"}))]);
    let mut run = plan.start(inputs, plan.required()).unwrap();
    assert!(matches!(run.poll(0),Ok(Event::Complete(v)) if v=="${{ text }}: }} ${{ literal }}"));
}

#[test]
fn composition_preserves_state_and_expression_types() {
    let source = r"version: 1
imports: {advance: tasks/advance.yml}
steps:
  - id: count
    repeat: 5
    as: cursor
    initial: 0
    while: cursor < 8
    until: cursor == 6
    do:
      - id: next
        call: advance
        with: {n: '${{ cursor }}'}
  - id: select
    for_each: [1,2,3,4,5]
    as: item
    continue_if: item % 2 == 0
    break_if: item == 4
    do:
      - {id: compute, set: '${{ steps.count.result + item * 2 }}'}
  - id: size
    assert: length(steps.select.result) == 2 && contains(steps.select.result, 12)
outputs: ${{ get(steps.select.result, 0) }}
";
    let def = "inputs: {n: {type: integer}}\nsteps: [{id: add, set: '${{ inputs.n + 2 }}'}]";
    assert!(Workflow::parse(source).is_err());
    let plan = Workflow::parse_with(source, |path| {
        assert_eq!(path, "tasks/advance.yml");
        Ok(def.into())
    })
    .unwrap();
    let mut run = plan.start(Map::new(), plan.required()).unwrap();
    assert!(matches!(run.poll(0).unwrap(),Event::Complete(value) if value==8));
    assert!(
        Workflow::parse_with(&source.replace("tasks/", "../"), |_| panic!("unsafe read")).is_err()
    );
    assert!(
        Workflow::parse_with(source, |_| Ok("steps: [{id: x, call: advance}]".into())).is_err()
    );
}

#[test]
fn bounded_each_refills_available_slots_and_collects_in_order() {
    let plan = Workflow::parse(
        r"version: 1
connections: [github]
steps:
  - id: check
    for_each: [1,2,3]
    concurrency: 2
    as: pr
    do:
      - id: review
        openapi: github.review
        with: {number: '${{ pr }}'}
",
    )
    .unwrap();
    assert!(plan.start(Map::new(), &BTreeSet::new()).is_err());
    let mut run = plan.start(Map::new(), plan.required()).unwrap();
    let a = request(&mut run, 0);
    let b = request(&mut run, 0);
    assert!(matches!(run.poll(0).unwrap(), Event::Waiting { .. }));
    run.complete(b.ticket, 1, Completion::Success(json!(2)))
        .unwrap();
    let c = request(&mut run, 2);
    assert!(matches!(c.action,Action::Api{arguments,..} if arguments["number"]==3));
    for (ticket, n) in [(c.ticket, 3), (a.ticket, 1)] {
        run.complete(ticket, 3, Completion::Success(json!(n)))
            .unwrap();
    }
    assert!(matches!(run.poll(4).unwrap(),Event::Complete(v) if v==json!([1,2,3])));
}

#[test]
fn bounded_failures_do_not_dispatch_later_effects() {
    for step in [
        "repeat: 2, as: n, until: false, do: [{id: inner, set: 1}]",
        "set: '${{ 1 / 0 }}'",
        "set: '${{ 9223372036854775807 + 1 }}'",
    ] {
        let plan = Workflow::parse(&format!(
            "version: 1\nsteps: [{{id: bad, {step}}}, {{id: x, run: [write]}}]"
        ))
        .unwrap();
        let mut run = plan.start(Map::new(), plan.required()).unwrap();
        assert!(matches!(run.poll(0).unwrap(), Event::Failed(_)));
    }
}
