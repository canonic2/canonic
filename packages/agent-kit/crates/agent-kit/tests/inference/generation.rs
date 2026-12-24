use super::{Format, Value, json};
use canonic_agent_kit::sessions::{
    Error,
    inference::generation::{Choice, Output, Requirement, Runner, run},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::time::{Instant, sleep};

fn check(job: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("clock")
        .block_on(job);
}

fn agent(instance: &str) -> Choice<'_> {
    Choice {
        instance,
        model: "custom",
        options: None,
        runner: Runner::Agent,
    }
}

#[test]
fn an_unconfirmed_provider_can_run_but_a_project_denial_never_dispatches() {
    check(async {
        for status in ["ready", "pending", "exhausted", "missing", "disabled"] {
            let primary = json!({"effort":"high"});
            let fallback = json!({"thinking":false});
            let choices = [
                Choice {
                    options: Some(&primary),
                    ..agent("personal")
                },
                Choice {
                    options: Some(&fallback),
                    ..agent("work")
                },
            ];
            let mut attempts = Vec::new();
            let (selected, result) = run(
                &choices,
                Requirement::Text,
                None,
                async |choice| {
                    attempts.push(choice.instance);
                    let available =
                        choice.instance == "work" || matches!(status, "ready" | "pending");
                    Ok(available.then_some(choice.instance))
                },
                async |choice, permit| {
                    assert_eq!(choice.instance, permit);
                    Ok(choice.options)
                },
            )
            .await
            .expect("eligible");
            if matches!(status, "ready" | "pending") {
                assert_eq!(attempts, ["personal"]);
                assert_eq!(selected.instance, "personal");
                assert_eq!(result, Some(&primary));
            } else {
                assert_eq!(attempts, ["personal", "work"]);
                assert_eq!(selected.instance, "work");
                assert_eq!(result, Some(&fallback));
            }
        }

        let result = run(
            &[agent("disabled"), agent("project-denied")],
            Requirement::Text,
            None,
            async |_| Ok(None::<()>),
            async |_, ()| Ok(()),
        )
        .await;
        assert!(matches!(result, Err(Error::Configuration)));
    });
}

#[test]
fn checkout_investigation_cannot_reach_http_or_an_ordinary_agent() {
    check(async {
        let routes = [
            Choice {
                runner: Runner::Api(Format::Responses),
                ..agent("endpoint")
            },
            agent("writer"),
            Choice {
                runner: Runner::ReadOnlyAgent,
                ..agent("review")
            },
        ];
        let mut observed = Vec::new();
        let (chosen, ()) = run(
            &routes,
            Requirement::ReadOnlyCheckout,
            None,
            async |choice| {
                observed.push(choice.instance);
                Ok(Some(()))
            },
            async |choice, ()| {
                assert!(choice.request(None, "inspect", 100).is_err());
                Ok(())
            },
        )
        .await
        .expect("investigation");
        assert_eq!(chosen.instance, "review");
        assert_eq!(observed, ["review"]);
    });
}

#[test]
fn a_provider_update_and_generation_share_a_single_budget() {
    check(async {
        let routes = [agent("updating"), agent("other")];
        for (admission, generation, expected) in [(30, 1, 0), (20, 0, 0), (12, 9, 1), (1, 3, 1)] {
            let start = Instant::now();
            let mut sends = 0;
            let result = run(
                &routes,
                Requirement::Text,
                Some(start + Duration::from_secs(20)),
                async |_| {
                    sleep(Duration::from_secs(admission)).await;
                    Ok(Some(()))
                },
                async |_, ()| {
                    sends += 1;
                    sleep(Duration::from_secs(generation)).await;
                    Ok(())
                },
            )
            .await;
            assert_eq!(sends, expected);
            if admission + generation >= 20 {
                assert!(matches!(result, Err(Error::Timeout)));
                assert_eq!(start.elapsed(), Duration::from_secs(20));
            } else {
                assert_eq!(result.expect("update complete").0.instance, "updating");
            }
        }
    });
}

#[test]
fn admission_errors_and_ambiguous_delivery_do_not_advance_the_list() {
    check(async {
        for delivered in [true, false] {
            let mut admitted = Vec::new();
            let result = run(
                &[agent("primary"), agent("unrelated")],
                Requirement::Text,
                None,
                async |choice| {
                    admitted.push(choice.instance);
                    if delivered {
                        Ok(Some(()))
                    } else {
                        Err(Error::Login)
                    }
                },
                async |_, ()| Err::<(), _>(Error::Process),
            )
            .await;
            assert_eq!(admitted, ["primary"]);
            if delivered {
                assert!(matches!(result, Err(Error::Process)));
            } else {
                assert!(matches!(result, Err(Error::Login)));
            }
        }
    });
}

#[test]
fn model_fallback_builds_one_native_request_and_validates_the_completed_result() {
    check(async {
        let unsupported = json!({"temperature":0.9});
        let options = json!({"temperature":0.1});
        let routes = [
            Choice {
                options: Some(&unsupported),
                ..agent("work")
            },
            Choice {
                model: "fast",
                runner: Runner::Api(Format::ChatCompletions),
                options: Some(&options),
                ..agent("work")
            },
        ];
        let (selected, step) = run(
            &routes,
            Requirement::Text,
            None,
            async |choice| Ok((choice.model == "fast").then_some(())),
            async |choice, ()| {
                let request = choice.request(None, "  original  ", 80)?;
                assert_eq!(
                    request.body(),
                    &json!({"model":"fast","messages":[{"role":"user","content":"  original  "}],
                        "temperature":0.1,"max_completion_tokens":80})
                );
                request.receive(
                    json!({"choices":[{"finish_reason":"stop","message":{
                        "role":"assistant","content":"{\"title\":\"Example\"}"
                    }}],"usage":{"total_tokens":21}})
                    .to_string()
                    .as_bytes(),
                )
            },
        )
        .await
        .expect("complete");
        assert_eq!(selected.model, "fast");
        let data: BTreeMap<String, String> = Output::Json.decode_step(&step).expect("title");
        assert_eq!(data["title"], "Example");
        assert_eq!(step.usage, Some(json!({"total_tokens":21})));
    });
}

#[test]
fn prose_is_opt_in_and_malformed_or_truncated_structured_output_stays_private() {
    let text = r#"Result {"title":"} \"sample\"","nested":{"id":3}} after"#;
    assert!(Output::Json.decode::<Value>(text).is_err());
    let value: Value = Output::FirstObject.decode(text).expect("first");
    assert_eq!(value["nested"]["id"], 3);
    assert_eq!(value["title"], "} \"sample\"");
    let error = Output::FirstObject
        .decode::<Value>(r#"{private detail} {"title":"other"}"#)
        .expect_err("invalid first object");
    assert!(!error.to_string().contains("private"));
    let choice = Choice {
        runner: Runner::Api(Format::Messages),
        ..agent("work")
    };
    let step = choice
        .request(None, "subject", 32)
        .expect("prepared")
        .receive(
            json!({"role":"assistant","stop_reason":"max_tokens",
                "content":[{"type":"text","text":"{\"title\":\"bad\"}"}]})
            .to_string()
            .as_bytes(),
        )
        .expect("partial");
    assert!(Output::Json.decode_step::<Value>(&step).is_err());
    assert!(
        Output::Json
            .decode::<BTreeMap<String, String>>(r#"{"title":0}"#)
            .is_err()
    );
}
