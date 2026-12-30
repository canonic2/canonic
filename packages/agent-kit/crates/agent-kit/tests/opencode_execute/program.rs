use super::*;
use canonic_agent_kit::opencode::tools::execute::Program;

#[test]
fn job_offers_and_first_line_options_are_independent_of_file_access() {
    use canonic_agent_kit::opencode::{config::Release, tools::execute::Scheduling};
    let legacy = Scheduling::native(Release::V2_7_0, false);
    assert!(legacy.cancel("Stop").is_none());
    let raw = "// @options: { \"background\": true, \"timeout\": 5000 }\nreturn 1";
    let (plain, header) = legacy.decode(raw, 128).unwrap();
    assert!(header.is_none() && plain["code"] == raw);
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../support/opencode-execute.json")).unwrap();
    for mode in [
        Scheduling::native(Release::V2_7_0, true),
        Scheduling::native(Release::Development, false),
        Scheduling::native(Release::Development, true),
    ] {
        assert_eq!(mode.execute("Run", true), expected);
        assert!(mode.execute("Run", false).get("freeform").is_none());
        assert_eq!(
            mode.cancel("Stop").unwrap()["inputSchema"]["properties"]["ids"]["minItems"],
            1
        );
        let (mut parsed, line) = mode.decode(raw, 128).unwrap();
        assert!(legacy.parse("ses_request", &parsed, 128).is_err());
        let script = mode.parse("ses_request", &parsed, 128).unwrap();
        assert_eq!(script.code(), "return 1");
        assert_eq!(script.foreground(Duration::from_secs(42)), Duration::ZERO);
        assert_eq!(mode.replay("ses_request", &parsed, line, 128).unwrap(), raw);
        parsed["background"] = false.into();
        let fresh = mode.replay("ses_request", &parsed, line, 128).unwrap();
        assert_ne!(fresh, raw);
        assert_eq!(mode.decode(&fresh, 128).unwrap().0, parsed);
        assert_eq!(
            mode.parse("ses_request", &parsed, 128)
                .unwrap()
                .foreground(Duration::ZERO),
            Duration::from_secs(5)
        );
        assert!(mode.decode(raw, 5).is_err());
        assert!(mode.decode("// @options: null\nrun()", 128).is_err());
        assert!(mode.replay("ses_request", &plain, None, 128).is_err());
    }
}

#[test]
fn release_wait_cap_is_independent_of_the_apps_deadline() {
    use canonic_agent_kit::opencode::config::Release::{V2_6_7, V2_7_0};
    let request = json!({"code":"return 1","timeout":800_000});
    let program = Program::parse("ses_request", &request, 1024).unwrap();
    assert_eq!(
        program.opencode_foreground(V2_6_7),
        Duration::from_secs(800)
    );
    assert_eq!(
        program.opencode_foreground(V2_7_0),
        Duration::from_secs(600)
    );
    let immediate = json!({"code":"return 1","background":true});
    assert_eq!(
        Program::parse("ses_request", &immediate, 1024)
            .unwrap()
            .opencode_foreground(V2_7_0),
        Duration::ZERO
    );
}

#[test]
fn data_blocks_keep_source_lines_and_never_execute_their_contents() {
    let source = concat!(
        "// @input: sample <<'END'\r\n",
        "throw new Error('data')\r\n",
        "literal ${1+1}\r\n",
        "END\r\n",
        "//@input: file << STOP\n",
        "first\n",
        "STOP\n",
        "console.log('received',sessionID)\n",
        "const row = await tools.files.read({file:inputs.file})\n",
        "return [row.file,inputs.sample,typeof files]\n",
    );
    let args = json!({"code":source,"timeout":333});
    let program = Program::parse("ses_fixture", &args, 1024).unwrap();
    assert_eq!(
        program.foreground(Duration::from_secs(8)),
        Duration::from_millis(333)
    );
    assert_eq!(
        program.code().lines().nth(7),
        Some("console.log('received',sessionID)")
    );
    let mut app = App::default();
    let report = program
        .run(
            &catalog(false),
            &limits(),
            &Cancel::default(),
            &mut app,
            None,
        )
        .unwrap();
    assert_eq!(report.logs, ["received ses_fixture"]);
    assert_eq!(
        report.value,
        json!([
            "first",
            "throw new Error('data')\r\nliteral ${1+1}",
            "undefined"
        ])
    );
    assert_eq!(app.checked, ["first"]);
}

#[test]
fn empty_and_trailing_data_and_repeated_delimiters_keep_distinct_meanings() {
    let args = json!({"code":"// @input: empty <<E\nE\n// @input: _b <<\"E\"\nx\n\nE\nreturn inputs\nE","background":true});
    let program = Program::parse("ses_case", &args, 512).unwrap();
    assert_eq!(
        program.bindings(),
        json!({"sessionID":"ses_case","inputs":{"empty":"","_b":"x\n"}})
    );
    assert_eq!(program.collision(), Some((3, 8)));
    assert_eq!(program.foreground(Duration::from_secs(20)), Duration::ZERO);
    let args = json!({"code":"return typeof inputs\n// @input: sample <<E"});
    let program = Program::parse("ses_case", &args, 512).unwrap();
    assert_eq!(program.bindings(), json!({"sessionID":"ses_case"}));
    assert_eq!(
        program.foreground(Duration::from_secs(9)),
        Duration::from_secs(9)
    );
    assert_eq!(
        program
            .run(
                &catalog(false),
                &limits(),
                &Cancel::default(),
                &mut App::default(),
                None
            )
            .unwrap()
            .value,
        "undefined"
    );
}

#[test]
fn rejected_source_does_not_expose_block_contents_or_trigger_calls() {
    for bad in [
        json!({"code":"// @input: x <<A\nsecret"}),
        json!({"code":"// @input: x <<A\nA\n// @input: x <<B\nB"}),
        json!({"code":"x","timeout":0}),
        json!({"code":"x","background":"false"}),
        json!({"code":"x","inputs":{"x":1}}),
    ] {
        assert!(matches!(
            Program::parse("ses_case", &bad, 512),
            Err(Error::Input)
        ));
    }
    let args = json!({"code":"// @input: sample <<S\nfirst\nS\nreturn tools.files.read({file:inputs.sample})"});
    assert!(matches!(
        Program::parse("ses_case", &args, 5),
        Err(Error::Limit)
    ));
    let mut app = App {
        deny_script: true,
        ..App::default()
    };
    let program = Program::parse("ses_case", &args, 512).unwrap();
    assert!(matches!(
        program.run(
            &catalog(false),
            &limits(),
            &Cancel::default(),
            &mut app,
            None
        ),
        Err(Error::Target)
    ));
    assert_eq!(app.checked.len(), 0);
}
