use super::oauth;
use canonic_agent_kit::opencode::api::{
    Error,
    automation::lifecycle::{Completion, Expiry, Failures, Outcome, Record, Source},
};
use serde_json::{Value, json};

const TIMING: Expiry = Expiry::OPENCODE;

fn following(trigger: &Value, zone: &str, phase: u64, now: u64) -> Result<u64, Error> {
    assert_eq!(zone, "UTC");
    assert_eq!(trigger["every"], "1 second");
    Ok(phase + ((now - phase) / 1000 + 1) * 1000)
}

#[test]
#[ignore = "requires the installed lifecycle and private runtime"]
fn isolated_automation_storage_matches_timer_and_event_transitions() {
    let info = json!({"id":"aut_test","projectID":"project","sessionID":"ses_actor","directory":"/project",
        "name":"example","tz":"UTC","action":{"type":"code","code":"return {}"},"state":{"initial":true},
        "trigger":{"type":"every","every":"1 second"},"nextDueAt":100_000});
    let timer = Record::new(&info, None, 1, TIMING).unwrap();
    let ticket = timer.claim(Source::Scheduled, 160_000, TIMING).unwrap();
    assert!(ticket.late(60_000));
    let fired = timer
        .settle(
            &ticket,
            Completion {
                ran: Some(160_000),
                updated: Some(161_011),
                outcome: Some(Outcome::Late),
                failures: Some(Failures::Reset),
                state: Some(json!({"count":1})),
                output: Some("observed".into()),
                ..Completion::default()
            },
            161_011,
            &mut following,
        )
        .unwrap();
    let paused = fired.pause(161_500, None).unwrap();
    let resumed = paused.resume(162_500, TIMING, &mut following).unwrap();
    let manual = resumed.claim(Source::Manual, 162_600, TIMING).unwrap();
    let edited = resumed
        .settle(
            &manual,
            Completion {
                ran: Some(162_600),
                state: Some(Value::Null),
                updated: Some(162_600),
                outcome: Some(Outcome::Fired),
                ..Completion::default()
            },
            162_600,
            &mut following,
        )
        .unwrap();
    let disabled = edited.defer(2, 162_900, 170_000).unwrap();
    let timers = [timer, fired, paused, resumed, edited, disabled].map(|item| item.row().unwrap());

    let mut watched = info;
    watched.as_object_mut().unwrap().remove("nextDueAt");
    watched["trigger"] = json!({"type":"event","server":"local","event":"changed"});
    watched["expires"] = 1000.into();
    let start = Record::new(&watched, Some("build"), 10, TIMING).unwrap();
    let message = start
        .claim(
            Source::Event {
                cursor: Some("p1".into()),
            },
            11,
            TIMING,
        )
        .unwrap();
    let advanced = start
        .settle(&message, Completion::default(), 11, &mut following)
        .unwrap();
    let pause = advanced.pause(12, None).unwrap();
    let resume = pause.resume(15, TIMING, &mut following).unwrap();
    let retry = resume.defer(0, 16, 17).unwrap();
    let closed = retry.expire(1000, TIMING).unwrap();
    let watches = [start, advanced, pause, resume, retry, closed].map(|item| item.row().unwrap());
    let data = json!({"timers":timers,"watches":watches});
    oauth::exercise_input(
        "AGENT_KIT_LIVE_LIFECYCLE",
        serde_json::to_vec(&data).unwrap(),
    );
}
