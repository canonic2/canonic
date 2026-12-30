#![cfg(feature = "opencode-execute")]
use canonic_agent_kit::opencode::{
    definitions::Resource,
    tools::{
        Error,
        execute::{Call, Cancel, Catalog, Host, Limits, Reply, Review, Tool},
    },
};
use serde_json::json;
use std::time::{Duration, Instant};

#[path = "opencode_execute/agents.rs"]
mod agents;
#[path = "opencode_execute/downloads.rs"]
mod downloads;
#[path = "opencode_execute/files.rs"]
mod files;
#[path = "opencode_execute/job.rs"]
mod job;
#[path = "opencode_execute/local.rs"]
mod local;
#[path = "opencode_execute/program.rs"]
mod program;
#[path = "fixtures/service.rs"]
mod service;
#[path = "fixtures/code_files.rs"]
mod storage;
#[path = "opencode_execute/uploads.rs"]
mod uploads;

fn limits() -> Limits {
    Limits {
        memory_bytes: 16 * 1024 * 1024,
        wire_bytes: 64 * 1024,
        calls: 10,
        parallel: 5,
        timeout: Duration::from_secs(10),
    }
}

fn tool(direct: &str, path: Option<&str>) -> Tool {
    Tool {
        direct: direct.into(),
        path: path.map(String::from),
        description: "Read the approved file".into(),
        input_schema: json!({"type":"object","properties":{"file":{"type":"string"}},
            "additionalProperties":false,"required":["file"]}),
    }
}

fn catalog(fetch: bool) -> Catalog {
    Catalog::new(
        vec![tool("read", Some("files.read")), tool("mcp_hidden", None)],
        fetch,
    )
    .expect("example catalog")
}

#[derive(Default)]
struct App {
    deny_script: bool,
    stop_at_dispatch: bool,
    checked: Vec<String>,
    sent: Vec<Vec<String>>,
}

impl Host for App {
    fn approve(&mut self, review: Review<'_>) -> bool {
        match review {
            Review::Execute { check, body } => {
                assert_eq!(check.action, "execute");
                assert!(matches!(check.resource, Resource::Literal("*")));
                !self.deny_script && !body.is_empty()
            }
            Review::Nested(Call::Tool { definition, input }) => {
                assert_eq!(definition.direct, "read");
                let file = input["file"].as_str().expect("validated argument");
                self.checked.push(file.into());
                matches!(file, "first" | "second")
            }
            Review::Nested(Call::Fetch { url, init }) => {
                self.checked.push(url.clone());
                url == "https://example.com/" && init == &json!({})
            }
        }
    }

    fn dispatch(
        &mut self,
        calls: &[Call<'_>],
        _: Instant,
        cancel: &Cancel,
    ) -> Result<Vec<Reply>, Error> {
        if self.stop_at_dispatch {
            cancel.stop();
        }
        let mut sent = Vec::new();
        let mut replies = Vec::new();
        for call in calls {
            match call {
                Call::Tool { input, .. } => {
                    let name = input["file"].as_str().expect("file");
                    sent.push(name.into());
                    replies.push(Reply::Value(json!({"file":name,"other":"unreturned data"})));
                }
                Call::Fetch { url, .. } => {
                    sent.push(url.clone());
                    replies.push(Reply::Value(
                        json!({"url":url,"status":200,"headers":{"x-a":"yes"},"body":"[42]"}),
                    ));
                }
            }
        }
        self.sent.push(sent);
        Ok(replies)
    }
}

#[test]
fn optional_batch_guidance_tracks_host_limits_and_settled_calls_survive_a_denial() {
    use canonic_agent_kit::opencode::{instructions::Sections, tools::execute::Guidance};
    let mut caps = limits();
    caps.parallel = 3;
    let hints = Guidance::for_limits(&caps, true).unwrap();
    let mut prompt = Sections {
        system: Some("Host"),
        code_mode: None,
        tools: &[],
        ambient: &[],
        environment: &[],
        session: &[],
    };
    assert_eq!(prompt.ordered().collect::<Vec<_>>(), ["Host"]);
    prompt.code_mode = Some(&hints.system);
    assert_eq!(
        prompt.ordered().collect::<Vec<_>>(),
        ["Host", hints.system.as_str()]
    );
    assert!(hints.execute.contains("up to 3"));
    let mut app = App::default();
    let result = catalog(false)
        .run(
            r#"
      const outcomes = await Promise.allSettled([
        files.read({file:"first"}),files.read({file:"private"}),files.read({file:"second"})
      ])
      const follow = await files.read({file:outcomes[2].value.file})
      return [outcomes.map(item => item.status),follow.file]
    "#,
            &caps,
            &Cancel::default(),
            &mut app,
        )
        .unwrap();
    assert_eq!(
        result,
        json!([["fulfilled", "rejected", "fulfilled"], "second"])
    );
    assert_eq!(app.sent[0], ["first", "second"]);
    assert_eq!(app.sent[1], ["second"]);
    caps.calls = 1;
    assert!(
        !Guidance::for_limits(&caps, true)
            .unwrap()
            .system
            .contains("allSettled")
    );
    caps.parallel = 0;
    assert!(Guidance::for_limits(&caps, false).is_none());
}

#[test]
fn parallel_calls_form_one_batch_and_results_feed_the_next_round() {
    let mut app = App::default();
    let result = catalog(false)
        .run(
            r#"
      const [a, b] = await Promise.all([
        files.read({file:"first"}), files.read({file:"second"})
      ])
      const c = await files.read({file:b.file})
      return [c.file,a.file]
    "#,
            &limits(),
            &Cancel::default(),
            &mut app,
        )
        .unwrap();
    assert_eq!(result, json!(["second", "first"]));
    assert_eq!(app.checked, ["first", "second", "second"]);
    assert_eq!(app.sent[0], ["first", "second"]);
    assert_eq!(app.sent[1], ["second"]);
}

#[test]
fn denied_calls_reject_only_their_own_promise_and_schema_failures_precede_dispatch() {
    let mut app = App::default();
    let source = r#"
      const denied = files.read({file:"private"}).catch(() => "denied")
      const allowed = files.read({file:"first"})
      return [(await allowed).file,await denied]
    "#;
    let engine = catalog(false);
    let result = engine
        .run(source, &limits(), &Cancel::default(), &mut app)
        .unwrap();
    assert_eq!(result, json!(["first", "denied"]));
    assert_eq!(app.sent[0], ["first"]);
    let invalid = r#"return Promise.all([files.read({file:"second"}),files.read({file:false})])"#;
    assert!(
        engine
            .run(invalid, &limits(), &Cancel::default(), &mut app)
            .is_err()
    );
    assert_eq!(app.sent.len(), 1);
    assert_eq!(app.checked, ["private", "first"]);
    app.deny_script = true;
    assert!(matches!(
        engine.run(source, &limits(), &Cancel::default(), &mut app),
        Err(Error::Target)
    ));
}

#[test]
fn direct_fallback_and_nested_catalogs_respect_explicit_visibility() {
    let engine = catalog(false);
    let names = |enabled| {
        engine
            .direct(enabled)
            .map(|item| item.direct.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(true), ["mcp_hidden"]);
    assert_eq!(names(false), ["read", "mcp_hidden"]);
    assert_eq!(engine.nested().count(), 1);
    for (left, right) in [
        ("a", "a.b"),
        ("a.b", "a"),
        ("a.b", "a.b"),
        ("fetch", "a"),
        ("a", "x.__proto__"),
    ] {
        assert!(
            Catalog::new(
                vec![tool("one", Some(left)), tool("two", Some(right))],
                false
            )
            .is_err()
        );
    }
}

#[test]
fn each_invocation_has_a_fresh_realm_without_ambient_capabilities() {
    let engine = catalog(false);
    let mut app = App::default();
    let cancel = Cancel::default();
    let result = engine
        .run(
            r#"
      globalThis.marker = "temporary"
      return [typeof fetch, typeof require, typeof process, typeof setTimeout, typeof mcp_hidden]
    "#,
            &limits(),
            &cancel,
            &mut app,
        )
        .unwrap();
    assert_eq!(
        result,
        json!([
            "undefined",
            "undefined",
            "undefined",
            "undefined",
            "undefined"
        ])
    );
    assert_eq!(
        engine
            .run("return typeof marker", &limits(), &cancel, &mut app)
            .unwrap(),
        "undefined"
    );
    assert!(
        engine
            .run("return import('fs')", &limits(), &cancel, &mut app)
            .is_err()
    );
    let error = engine
        .run(
            "throw Error('private detail')",
            &limits(),
            &cancel,
            &mut app,
        )
        .unwrap_err();
    assert!(!error.to_string().contains("private"));
    assert_eq!(app.sent, Vec::<Vec<String>>::new());
}

#[test]
fn fetch_is_explicit_and_routes_through_the_same_authority() {
    let engine = catalog(true);
    let mut app = App::default();
    let value = engine
        .run(
            r#"
      const response = await fetch("https://example.com")
      const data = await response.json()
      return [response.status,response.headers.get("X-A"),data[0]]
    "#,
            &limits(),
            &Cancel::default(),
            &mut app,
        )
        .unwrap();
    assert_eq!(value, json!([200, "yes", 42]));
    assert!(
        engine
            .run(
                "return fetch('file:///hidden')",
                &limits(),
                &Cancel::default(),
                &mut app
            )
            .is_err()
    );
    assert!(
        engine
            .run(
                "return fetch('https://unapproved.example.com')",
                &limits(),
                &Cancel::default(),
                &mut app
            )
            .is_err()
    );
    assert_eq!(app.sent.len(), 1);
}

#[test]
fn budgets_reject_unsettled_unawaited_or_excess_work_and_cancellation_is_final() {
    let engine = catalog(false);
    let cancel = Cancel::default();
    let mut app = App::default();
    let small = Limits {
        parallel: 1,
        ..limits()
    };
    for code in [
        "await new Promise(() => {})",
        "files.read({file:'first'});return 4",
        "return Promise.all([files.read({file:'first'}),files.read({file:'second'})])",
        "return 'x'.repeat(70000)",
    ] {
        assert!(engine.run(code, &small, &cancel, &mut app).is_err());
    }
    assert_eq!(app.sent, Vec::<Vec<String>>::new());
    app.stop_at_dispatch = true;
    let code = "await files.read({file:'first'});return files.read({file:'second'})";
    assert!(matches!(
        engine.run(code, &small, &cancel, &mut app),
        Err(Error::Limit)
    ));
    assert_eq!(app.sent.len(), 1);
    assert!(engine.run("return 2", &small, &cancel, &mut app).is_err());
}

#[test]
fn a_busy_script_cannot_outlive_its_interrupt_budget() {
    let short = Limits {
        timeout: Duration::from_millis(100),
        ..limits()
    };
    let result = catalog(false).run(
        "for (;;) {}",
        &short,
        &Cancel::default(),
        &mut App::default(),
    );
    assert!(matches!(result, Err(Error::Limit)));
}
